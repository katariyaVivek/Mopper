//! The Mopper window: one screen, Water look (decisions 16 and 17).
//!
//! Left: free space, the selected drive's tank, the largest folders beside it,
//! and the other drives. Right: Windows-managed storage, then the two fixed
//! cleanup groups (decision 12). Bottom: a dock whose button names what
//! cleaning would do (decision 10). Everything opens in place; nothing opens a
//! new page. Layout, palette and copy rules are in docs/wireframes.md.

use crate::a11y;
use crate::clean::{self, Receipt};
use crate::elevated;
use crate::history;
use crate::knowledge;
use crate::model::*;
use crate::motion::{self, Motion};
use crate::platform::{self, is_within, AppSource, InstalledApp, KnownDirs, WinTool};
use crate::scanner::{Command, Scan};
use crate::uninstall;
use crate::walk;
use eframe::egui::{
    self,
    epaint::text::VariationCoords,
    text::{ByteIndex, LayoutJob, LayoutSection},
    Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, FontTweak, Frame,
    Id, Margin, Mesh, Pos2, Rect, RichText, Sense, Shape, Stroke, TextFormat, Ui, UiBuilder, Vec2,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ------------------------------------------------------------- palette --
// Contrast ratios (WCAG) are listed in docs/wireframes.md.

const ABYSS: Color32 = Color32::from_rgb(0x07, 0x13, 0x1F);
const DEEP: Color32 = Color32::from_rgb(0x0C, 0x1E, 0x2E);
const CURRENT: Color32 = Color32::from_rgb(0x12, 0x29, 0x3D);
const SHORE: Color32 = Color32::from_rgb(0x1E, 0x3A, 0x52);
const OUTLINE: Color32 = Color32::from_rgb(0x59, 0x7C, 0x98);
const RETRY_TRACK_STROKE: Color32 = OUTLINE;
const FOAM: Color32 = Color32::from_rgb(0xEA, 0xF3, 0xFA);
const MIST: Color32 = Color32::from_rgb(0x93, 0xAE, 0xC4);
const WATER: Color32 = Color32::from_rgb(0x0B, 0x70, 0xA4);
const WATER_HOVER: Color32 = Color32::from_rgb(0x0F, 0x7E, 0xB8);
const WATER_PRESSED: Color32 = Color32::from_rgb(0x08, 0x57, 0x80);
const SHALLOWS: Color32 = Color32::from_rgb(0x8F, 0xD8, 0xFF);
const SAFE: Color32 = Color32::from_rgb(0x3C, 0xCB, 0x9A);
const CAUTION: Color32 = Color32::from_rgb(0xF2, 0xB4, 0x53);

const SIZE_COL: f32 = 112.0;
const ROW_RIGHT_RESERVE: f32 = 40.0 + SIZE_COL + 12.0;
const ROW_MID_MIN_W: f32 = 60.0;
/// *Installed apps* shows its largest this many until *Show all*.
const APPS_SHOWN: usize = 12;
/// *Inspected folder* shows its largest this many child folders until *Show all*.
const INSPECT_CHILDREN_SHOWN: usize = 12;
/// How long Windows must go on not listing an uninstalled app before Mopper
/// looks for what it left, or how long an app must stay listed after its
/// uninstaller process exits before Mopper stops blocking.
const SETTLE: Duration = Duration::from_secs(3);
/// How long a clicked copy link shows "Copied" before returning to its label.
const COPIED_FOR: Duration = Duration::from_secs(2);
/// How long Mopper waits for an uninstaller before showing a reminder to
/// click *Stop waiting* if it was cancelled or closed.
const WAIT_REMINDER: Duration = Duration::from_secs(120);
/// How long Mopper waits for an active cleaner or elevated retry to drain on
/// window close before offering a *Close anyway* escape hatch.
const CLOSE_DRAIN_GRACE: Duration = Duration::from_secs(5);
const ROW_H: f32 = 40.0;
/// Minimum interactive target size (logical px) per WCAG 2.2 SC 2.5.8 Target Size (Minimum).
const MIN_TARGET: f32 = 24.0;
/// Rows smaller than this sit behind "Show N more" (fixed per finding, so
/// rows never move on their own).
const SMALL_ROW: u64 = 100 * 1024 * 1024;

fn semi() -> FontFamily {
    FontFamily::Name("semi".into())
}

fn display() -> FontFamily {
    FontFamily::Name("display".into())
}

// --------------------------------------------------------------- state --

#[derive(Clone, Debug, PartialEq)]
enum DriveStatus {
    NotScanned,
    Queued,
    Scanning(Instant),
    Stopped,
    Done(f32),
    Failed(String),
}

struct DriveState {
    info: Drive,
    tree: DirNode,
    root_files: Vec<(String, u64)>,
    status: DriveStatus,
    /// Folders Windows refused outright on this drive, for *Retry as
    /// administrator* (decision 20).
    denied: Vec<PathBuf>,
}

/// One folder *Retry as administrator* measures, and what its size counts
/// toward.
struct RetryJob {
    job: elevated::Job,
    targets: Vec<RetryTarget>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum RetryTarget {
    Drive(usize),
    Finding(usize),
}

type RetryFn = fn(
    &[elevated::Job],
    &elevated::RetryCancel,
    &mut dyn FnMut(usize, elevated::Measured),
) -> Result<usize, elevated::Failure>;

/// An in-flight *Retry as administrator* streaming per-folder measurements.
/// Dropping it cancels the elevated helper cooperatively.
struct RetryState {
    handle: Option<std::thread::JoinHandle<Result<usize, elevated::Failure>>>,
    jobs: Vec<RetryJob>,
    rx: std::sync::mpsc::Receiver<(usize, elevated::Measured)>,
    results: Vec<Option<elevated::Measured>>,
    done: usize,
    cancel: elevated::RetryCancel,
    cancelling: bool,
}

impl Drop for RetryState {
    fn drop(&mut self) {
        if self.handle.is_some() {
            self.cancel.cancel();
        }
    }
}

impl DriveState {
    fn letter(&self) -> String {
        let s = self.info.root.display().to_string();
        let t = s.trim_end_matches(['\\', '/']);
        if t.len() <= 2 {
            return if t.is_empty() { s } else { t.to_string() };
        }
        // Not a drive letter (the Linux dev build scans a folder): use its name.
        self.info
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(s)
    }
    fn scanned(&self) -> bool {
        matches!(self.status, DriveStatus::Done(_))
    }
}

/// Something Windows manages that Mopper explains but never cleans.
struct Managed {
    name: &'static str,
    consequence: &'static str,
    bytes: Option<u64>,
    action: ManagedAction,
}

#[derive(Clone, Copy, PartialEq)]
enum ManagedAction {
    Tool(WinTool),
    Directions {
        text: &'static str,
        command: &'static str,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryAction {
    Tool(WinTool),
    RetryAdmin,
    ScanAgain,
    OpenFinding(usize),
}

impl RecoveryAction {
    fn label(self) -> &'static str {
        match self {
            RecoveryAction::Tool(t) => t.label(),
            RecoveryAction::RetryAdmin => "Retry as administrator",
            RecoveryAction::ScanAgain => "Scan again",
            RecoveryAction::OpenFinding(_) => "Open details",
        }
    }

    fn trigger(self, c: &mut Clicks) {
        match self {
            RecoveryAction::Tool(t) => c.tool = Some(t),
            RecoveryAction::RetryAdmin => c.retry = true,
            RecoveryAction::ScanAgain => c.scan_again = true,
            RecoveryAction::OpenFinding(i) => {
                c.toggle_open = Some(i);
                c.scroll_to_open = true;
            }
        }
    }
}

/// Clicks collected while drawing, applied afterwards.
#[derive(Default)]
struct Clicks {
    toggle_check: Option<usize>,
    toggle_open: Option<usize>,
    /// When set alongside `toggle_open`, expand the row (never collapse it) and
    /// scroll it into view on the next frame.
    scroll_to_open: bool,
    group_box: Option<Group>,
    show_more: Option<Group>,
    managed: bool,
    directions: Option<&'static str>,
    dismiss_directions: bool,
    tool: Option<WinTool>,
    explorer: Option<PathBuf>,
    folder: Option<Vec<String>>,
    largest_all: bool,
    folder_children_all: Option<Vec<String>>,
    drive: Option<usize>,
    scan_drive: Option<usize>,
    kept: bool,
    /// Include or keep one piece of personal data: (finding, which).
    personal: Option<(usize, usize)>,
    details: bool,
    clean: Option<CleanClick>,
    stop_scan: bool,
    retry_clean: Option<usize>,
    scan_again: bool,
    /// Clipboard copy request: (target key, text to copy).
    copy: Option<(String, String)>,
    retry: bool,
    retry_cancel: bool,
    history_on: bool,
    history_forget: bool,
    history_open: bool,
    history_open_folder: bool,
    history_retry: bool,
    apps_open: bool,
    apps_all: bool,
    apps_query: Option<String>,
    apps_sort: Option<AppSort>,
    apps_sort_by_size: bool,
    /// *Uninstall* on a row of *Installed apps* (index into `apps_view`).
    uninstall_ask: Option<usize>,
    uninstall_go: bool,
    uninstall_stop: bool,
    uninstall_check: bool,
    uninstall_close: bool,
    uninstall_clean: bool,
    choose_folder: bool,
    inspect: Option<PathBuf>,
    inspect_confirm: bool,
    inspect_close: bool,
    inspect_child: Option<String>,
    inspect_breadcrumb: Option<PathBuf>,
    inspect_show_all: bool,
    close_guard: Option<CloseGuardClick>,
}

type InspectResult = (DirNode, Vec<(String, u64)>);

/// A running `mopper-inspect` thread. Dropping it cancels the walk.
struct InspectWalk {
    handle: Option<std::thread::JoinHandle<InspectResult>>,
    cancel: Arc<AtomicBool>,
    counters: Arc<walk::Counters>,
}

impl Drop for InspectWalk {
    fn drop(&mut self) {
        self.cancel.store(true, Relaxed);
    }
}

enum InspectStage {
    /// Target is on an unscanned external/network drive or an unlisted path:
    /// nothing has been read yet; wait for explicit confirmation.
    NeedConsent {
        drive_label: Option<String>,
        drive_kind: Option<DriveKind>,
    },
    /// Background `mopper-inspect` walk is running with `keep_min = 0`.
    Measuring {
        preview: Option<DirNode>,
        walk: InspectWalk,
    },
    /// Full subtree measured with `keep_min = 0` (no depth cap, small folders kept).
    Ready {
        root_node: DirNode,
        big_files: Vec<(String, u64)>,
    },
    /// User dropped a file: explain it in place and offer its parent folder.
    File { size: u64 },
    /// Target itself is a symbolic link or junction: never followed.
    Link,
    /// Path missing or inaccessible.
    Error(String),
}

struct InspectedCache {
    path: PathBuf,
    is_file: bool,
    apps_loaded: bool,
    explanation: knowledge::Explanation,
    crumbs: Vec<(String, PathBuf)>,
}

struct InspectedFolder {
    root_path: PathBuf,
    rel_path: Vec<String>,
    show_all: bool,
    stage: InspectStage,
    cache: Option<InspectedCache>,
}

impl InspectedFolder {
    fn current_path(&self) -> PathBuf {
        let mut p = self.root_path.clone();
        for c in &self.rel_path {
            p.push(c);
        }
        p
    }

    fn current_node(&self) -> Option<&DirNode> {
        let root = match &self.stage {
            InspectStage::Ready { root_node, .. } => Some(root_node),
            InspectStage::Measuring {
                preview: Some(p), ..
            } => Some(p),
            _ => None,
        }?;
        node_at(root, &self.rel_path)
    }

    fn refresh_big_files(&mut self) {
        let path = self.current_path();
        if let InspectStage::Ready { big_files, .. } = &mut self.stage {
            *big_files = top_direct_files(&path);
        }
    }

    fn is_measuring(&self) -> bool {
        matches!(self.stage, InspectStage::Measuring { .. })
    }
}

/// Largest direct files in a single directory (at most 5), ignoring cloud-only
/// placeholders. Used only for the on-demand *Inspected folder* card so
/// `DirNode` stays lean for full-drive scans.
fn top_direct_files(path: &Path) -> Vec<(String, u64)> {
    let mut big: Vec<(String, u64)> = Vec::new();
    let _ = walk::list_dir(path, &mut |e| {
        if !e.is_dir && !e.cloud {
            big.push((e.name_to_string(), e.size));
        }
    });
    big.sort_unstable_by_key(|a| std::cmp::Reverse(a.1));
    big.truncate(5);
    big
}

/// Sort order for *Installed apps* (explicit user choice; defaults to Largest).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AppSort {
    #[default]
    Largest,
    NameAsc,
    NameDesc,
}

impl AppSort {
    const ALL: [AppSort; 3] = [AppSort::Largest, AppSort::NameAsc, AppSort::NameDesc];

    fn label(self) -> &'static str {
        match self {
            AppSort::Largest => "Largest",
            AppSort::NameAsc => "Name A-Z",
            AppSort::NameDesc => "Name Z-A",
        }
    }
}

/// Filtered and sorted indices into `MopperApp::apps_view`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct VisibleApps {
    rows: Vec<usize>,
    matches: usize,
    total: usize,
    filtering: bool,
    job_row: Option<usize>,
}

/// Inputs that determine `VisibleApps` for `MopperApp::visible_apps_cache`.
#[derive(Clone, PartialEq, Eq)]
struct VisibleAppsKey {
    apps_view_rev: u64,
    apps_view_len: usize,
    apps_view_ptr: usize,
    apps_query: String,
    apps_sort: AppSort,
    apps_all: bool,
    uninstall_app: Option<InstalledApp>,
}

/// Cached `VisibleApps` paired with the inputs it was computed from.
struct VisibleAppsCache {
    key: VisibleAppsKey,
    visible: VisibleApps,
}

/// The drive index that holds `own`, falling back to drive 0 (matching
/// `drive_of` for the Linux dev setup).
fn app_drive_index(drives: &[DriveState], own: &Path) -> Option<usize> {
    drives
        .iter()
        .position(|d| is_within(own, &d.info.root))
        .or_else(|| (!drives.is_empty()).then_some(0))
}

/// An app in *Installed apps*, as listed when the card was opened.
struct AppRow {
    app: InstalledApp,
    /// Precomputed lowercase search/sort keys.
    name_lower: String,
    publisher_lower: String,
    /// Precomputed own install folder (from `uninstall::own_folder`).
    own_folder: Option<PathBuf>,
    /// Index into `MopperApp::drives` holding `own_folder` (with drive 0 fallback).
    drive_idx: Option<usize>,
    /// Its install folder's size as the drive walk measured it, and whether
    /// part of it couldn't be read. None: not measured.
    size: Option<(u64, bool)>,
    /// Uninstalled with Mopper since the card was opened.
    gone: bool,
}

impl AppRow {
    fn new(
        app: InstalledApp,
        size: Option<(u64, bool)>,
        dirs: &KnownDirs,
        drives: &[DriveState],
    ) -> Self {
        let name_lower = app.name.to_lowercase();
        let publisher_lower = app.publisher.to_lowercase();
        let own_folder = uninstall::own_folder(&app, dirs);
        let drive_idx = own_folder
            .as_deref()
            .and_then(|own| app_drive_index(drives, own));
        Self {
            app,
            name_lower,
            publisher_lower,
            own_folder,
            drive_idx,
            size,
            gone: false,
        }
    }
}

/// Uninstalling one app (decision 27), shown in place under its row.
struct UninstallJob {
    app: InstalledApp,
    stage: Stage,
}

enum Stage {
    /// "Uninstall it?", asked under its row.
    Ask,
    /// Windows is starting the uninstaller (its permission prompt may show).
    Starting(
        std::thread::JoinHandle<Result<Option<platform::UninstallProcess>, platform::NotStarted>>,
    ),
    /// The uninstaller runs; Mopper checks every second whether Windows
    /// still lists the app and whether the started process has exited.
    Waiting {
        checked: Instant,
        gone: Option<Instant>,
        process: Option<platform::UninstallProcess>,
        started: Instant,
        exited: Option<Instant>,
    },
    /// The started uninstaller process closed while Windows still lists the
    /// app (cancelled, repaired, failed, or handed off to another window).
    /// Non-blocking: offers *Check again* and *Close*.
    StillListed { checked_again: bool },
    /// Windows no longer lists it; Mopper looks for what it left.
    Looking(std::thread::JoinHandle<uninstall::Left>),
    /// What it left (finding indices, also under App leftovers), folders
    /// kept because another app uses them, and an install folder Mopper only
    /// shows. Asks whether to recycle the rows.
    Found {
        rows: Vec<usize>,
        shared: Vec<(PathBuf, String)>,
        elsewhere: Option<PathBuf>,
        stopped: bool,
    },
    /// It ended without anything to ask, in words, with an optional recovery action.
    Note {
        text: String,
        action: Option<RecoveryAction>,
    },
}

struct FoundView<'a> {
    name: &'a str,
    rows: &'a [usize],
    shared: &'a [(PathBuf, String)],
    elsewhere: Option<&'a Path>,
    stopped: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum CleanClick {
    Ask,
    Confirm,
    Cancel,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseGuardClick {
    KeepRunning,
    StopAndClose,
    CloseAnyway,
}

/// Intercepts window close while destructive cleanup or elevated retry is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseGuard {
    Idle,
    Prompt,
    Draining { started: Instant },
    ReadyToClose,
}

/// Cleaning happens in place, in the dock (decision 17): a first click asks,
/// a second click cleans. Changing the selection cancels the question.
/// Dropping `Running` cancels the cleaner cooperatively.
enum CleanState {
    Idle,
    Confirm,
    /// The cleaner thread, per-finding progress logs, and cooperative cancel flag.
    Running {
        handle: Option<std::thread::JoinHandle<CleanResult>>,
        logs: Vec<(usize, CleanLog)>,
        cancel: Arc<AtomicBool>,
        stopping: bool,
    },
}

impl Drop for CleanState {
    fn drop(&mut self) {
        if let CleanState::Running { handle, cancel, .. } = self {
            if handle.is_some() {
                cancel.store(true, Relaxed);
            }
        }
    }
}

/// What the cleaner has done so far for one finding, as it logs it.
type CleanLog = Arc<Mutex<clean::Log>>;

/// Why cleaning one finding didn't happen.
#[derive(Debug, PartialEq, Eq)]
enum CleanError {
    Refused(clean::Refused),
    SpawnFailed(String),
}

impl CleanError {
    fn text(&self) -> String {
        match self {
            CleanError::Refused(r) => r.text(),
            CleanError::SpawnFailed(e) => {
                format!("Mopper couldn't start cleaning ({e}). Nothing was cleaned.")
            }
        }
    }

    fn can_retry_inline(&self) -> bool {
        matches!(
            self,
            CleanError::Refused(
                clean::Refused::AppRunning { .. } | clean::Refused::RunningInside(_)
            )
        )
    }
}

/// What the cleaner thread hands back.
struct CleanResult {
    outcomes: Vec<(usize, Result<Receipt, CleanError>)>,
    /// The drive's Recycle Bin, read again after something was recycled.
    bin: Option<u64>,
    /// True if cleanup was cooperatively stopped by the user.
    stopped: bool,
}

/// What is ticked on the selected drive, by disposition (decision 10):
/// everything ticked, and the part this build cleans when you click.
#[derive(Default, Clone, Copy)]
struct Sel {
    now: u64,
    rec: u64,
    can_now: u64,
    can_rec: u64,
}

impl Sel {
    fn all(&self) -> u64 {
        self.now + self.rec
    }
    fn can(&self) -> u64 {
        self.can_now + self.can_rec
    }
    /// Ticked, but not cleaned by this build.
    fn later(&self) -> u64 {
        self.all() - self.can()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SaveKind {
    TurnOn,
    Scan,
    Cleaned,
    Retry,
}

struct PendingSave {
    snapshot: history::History,
    from_off: bool,
    kind: SaveKind,
    keys: Vec<String>,
    changes: Vec<history::Change>,
    cleaned: Vec<(u64, history::Cleaned)>,
    note_on_ok: Option<String>,
}

enum PendingOp {
    Save(PendingSave),
    Forget,
    Load { was_unreadable: bool },
    RetryOn(PendingSave),
}

/// Opt-in history (decision 19): where its file lives, what is in it, and
/// what this scan found changed.
struct HistoryState {
    /// `%LOCALAPPDATA%\Mopper`; None when Windows gave no such folder.
    dir: Option<PathBuf>,
    state: history::Loaded,
    /// What changed since earlier days, worked out as each part of this scan
    /// was kept, biggest growth first.
    changes: Vec<history::Change>,
    /// Keys already recorded and compared in this scan session, so
    /// `remember()` can run again after *Retry as administrator* or after
    /// scanning another drive without duplicating comparisons.
    kept_keys: std::collections::HashSet<String>,
    /// Whether `remember()` has processed this finished scan at least once.
    recorded_once: bool,
    /// Standard folders and catalog findings skipped because Windows refused
    /// some subfolders, per drive.
    skipped: Vec<history::Skipped>,
    /// Save or delete error surfaced in the top-of-list warning card.
    save_error: Option<String>,
    forget_pending: bool,
    /// Informational status note (e.g. history forgotten or skipped clean).
    note: Option<String>,
    /// *What grew* is open.
    open: bool,
    /// Single-writer background worker for history disk I/O.
    worker: history::HistoryWorker,
    /// Monotonic generation of the latest dispatched history job.
    op_gen: u64,
    /// Metadata for the in-flight/queued job matching `op_gen`.
    pending: Option<PendingOp>,
}

/// The last cleaning, for the dock.
#[derive(Default)]
struct Cleaned {
    drive: usize,
    deleted: u64,
    recycled: u64,
    /// Files and folders left in place for any reason (in use, refused,
    /// changed, no room in the Bin).
    left: u64,
    problems: usize,
    /// Findings Mopper refused to clean (nothing was cleaned there).
    refused: usize,
    /// First refused or problem finding index, for inline *Open details* in the dock.
    first_issue: Option<usize>,
    /// The cleaner stopped partway; the totals are what it logged before that.
    stopped: bool,
}

pub struct MopperApp {
    scan: Scan,
    dirs: KnownDirs,
    drives: Vec<DriveState>,
    findings: Vec<Finding>,
    /// Cached drive index per finding (parallel to `findings`).
    finding_drive: Vec<usize>,
    checked: Vec<bool>,
    /// Arrival order per group; never re-sorted (decision 12).
    order: [Vec<usize>; 2],
    apps: Vec<InstalledApp>,
    apps_loaded: bool,
    phase: String,
    auto_done: bool,
    drive_sel: usize,
    open_row: Option<usize>,
    /// One-shot scroll target set when clicking an inline *Open details* link.
    scroll_to_row: Option<usize>,
    open_kept: bool,
    /// Personal data you chose to include in cleaning: (finding, which).
    /// Everything else in `personal` is kept (decision 13).
    include_personal: std::collections::HashSet<(usize, usize)>,
    open_folder: Vec<String>,
    largest_all: bool,
    folder_children_all: std::collections::HashSet<Vec<String>>,
    /// Cached explanations for the active `open_folder` chain (up to depth 3).
    folder_explanations: std::collections::HashMap<PathBuf, knowledge::Explanation>,
    /// `apps_loaded` value when `folder_explanations` was last populated.
    folder_explanations_apps_loaded: bool,
    managed_open: bool,
    directions: Option<&'static str>,
    show_more: [bool; 2],
    details_open: bool,
    /// What cleaning did, per finding (same index as `findings`).
    outcome: Vec<Option<Result<Receipt, CleanError>>>,
    clean_state: CleanState,
    close_guard: CloseGuard,
    retry_only: Option<usize>,
    last_clean: Option<Cleaned>,
    /// Drive roots whose Recycle Bin size a finished clean re-measured since
    /// the last drive list. The scan's first-pass reading may still be on its
    /// way and was taken before the clean, so it must not overwrite these.
    bin_after_clean: Vec<PathBuf>,
    /// Known folders on no listed drive, which Mopper never reads.
    unlisted: Vec<(&'static str, PathBuf)>,
    /// Scans not yet finished: the first pass, then each drive the user
    /// opted in to. *Scan again* waits for none.
    scans_running: u32,
    /// True after the user stopped a scan early (until a new scan finishes or restarts).
    scan_stopped: bool,
    /// True after the user clicked Stop on an active scan while waiting for it to halt.
    stopping_scan: bool,
    /// *Scan again* was clicked and the scanner hasn't started over yet:
    /// what it sends until then belongs to the last scan and is dropped.
    restarting: bool,
    /// The drive that was selected before *Scan again*, chosen again once
    /// the new drive list arrives.
    reselect: Option<PathBuf>,
    /// *Retry as administrator* can help here (Windows, not already
    /// administrator).
    can_elevate: bool,
    /// *Retry as administrator* in progress, streaming per-folder updates.
    retry: Option<RetryState>,
    /// What the last retry did, in words.
    retry_note: Option<String>,
    /// How to measure as administrator: `elevated::retry_streaming_dyn`; tests swap it.
    retry_fn: RetryFn,
    history: HistoryState,
    /// The time now and a time's calendar date on this PC; tests fix both.
    clock: fn() -> u64,
    cal: history::Cal,
    /// Why the scan is paced; tests can swap this to exercise pacing status lines.
    pace_reason: fn() -> u8,
    /// *Installed apps* is open; all its rows, not just the largest.
    apps_open: bool,
    apps_all: bool,
    /// Its rows, listed when it was opened, largest first; never re-sorted
    /// while it stays open (decision 12).
    apps_view: Vec<AppRow>,
    /// Monotonic revision bumped whenever `apps_view` is replaced or reordered.
    apps_view_rev: u64,
    /// Live search text and explicit sort order inside *Installed apps*.
    apps_query: String,
    apps_sort: AppSort,
    /// True when in-place size backfill populated or updated at least one
    /// row's size while *Installed apps* stayed open.
    apps_sizes_updated: bool,
    /// Cached filtered/sorted indices into `apps_view`.
    visible_apps_cache: Option<VisibleAppsCache>,
    uninstall: Option<UninstallJob>,
    /// How Mopper reaches Windows to uninstall; tests swap it.
    os: uninstall::Os,
    /// True when OS client-area animations are disabled (Windows
    /// `SPI_GETCLIENTAREAANIMATION` == FALSE). Checked at startup and on focus.
    reduced_motion: bool,
    /// On-demand folder inspector card (read-only, unlimited depth).
    inspected: Option<InspectedFolder>,
    /// Non-blocking native folder picker thread (`mopper-pick`).
    picker: Option<std::thread::JoinHandle<Option<PathBuf>>>,
    /// How to pick a folder: `platform::pick_folder`; tests swap it.
    pick_fn: fn() -> Option<PathBuf>,
    /// Brief "Copied" confirmation on the last clicked copy link: (key, when).
    copied: Option<(String, Instant)>,
}

/// Wakes the window, for the scanner thread.
pub fn repaint_window() -> std::sync::Arc<dyn Fn() + Send + Sync> {
    std::sync::Arc::new(|| {
        if let Some(ctx) = crate::UI_CTX.get() {
            ctx.request_repaint();
        }
    })
}

impl MopperApp {
    pub fn new(cc: &eframe::CreationContext<'_>, scan: Scan) -> Self {
        setup_style(&cc.egui_ctx);
        let _ = crate::UI_CTX.set(cc.egui_ctx.clone());
        Self::with(scan, KnownDirs::from_env())
    }

    fn with(scan: Scan, dirs: KnownDirs) -> Self {
        let history_dir = history::folder(&dirs);
        let history_state = history_dir
            .as_deref()
            .map_or(history::Loaded::Off, history::load);
        MopperApp {
            scan,
            dirs,
            drives: vec![],
            findings: vec![],
            finding_drive: vec![],
            checked: vec![],
            order: [vec![], vec![]],
            apps: vec![],
            apps_loaded: false,
            phase: "Starting".into(),
            auto_done: false,
            drive_sel: 0,
            open_row: None,
            scroll_to_row: None,
            open_kept: false,
            include_personal: Default::default(),
            open_folder: vec![],
            largest_all: false,
            folder_children_all: Default::default(),
            folder_explanations: std::collections::HashMap::new(),
            folder_explanations_apps_loaded: false,
            managed_open: false,
            directions: None,
            show_more: [false, false],
            details_open: false,
            outcome: vec![],
            clean_state: CleanState::Idle,
            close_guard: CloseGuard::Idle,
            retry_only: None,
            last_clean: None,
            bin_after_clean: Vec::new(),
            unlisted: vec![],
            scans_running: 1,
            scan_stopped: false,
            stopping_scan: false,
            restarting: false,
            reselect: None,
            can_elevate: elevated::available(),
            retry: None,
            retry_note: None,
            retry_fn: elevated::retry_streaming_dyn,
            history: HistoryState {
                dir: history_dir,
                state: history_state,
                changes: vec![],
                kept_keys: Default::default(),
                recorded_once: false,
                skipped: vec![],
                save_error: None,
                forget_pending: false,
                note: None,
                open: false,
                worker: history::HistoryWorker::new(repaint_window()),
                op_gen: 0,
                pending: None,
            },
            clock: now_unix,
            cal: history::local_date,
            pace_reason: crate::pace::reason,
            apps_open: false,
            apps_all: false,
            apps_view: vec![],
            apps_view_rev: 0,
            apps_query: String::new(),
            apps_sort: AppSort::Largest,
            apps_sizes_updated: false,
            visible_apps_cache: None,
            uninstall: None,
            os: uninstall::WINDOWS,
            reduced_motion: platform::reduced_motion(),
            copied: None,
            inspected: None,
            picker: None,
            pick_fn: platform::pick_folder,
        }
    }

    /// Whether inspecting `path` requires explicit consent before touching the
    /// filesystem (decision 7): unscanned removable/network/other drives and
    /// unlisted paths (e.g. `\\server\share`) wait for a one-click confirmation.
    fn drive_needs_consent(&self, path: &Path) -> Option<(Option<String>, Option<DriveKind>)> {
        let matched = self
            .drives
            .iter()
            .filter(|d| is_within(path, &d.info.root))
            .max_by_key(|d| platform::norm(&d.info.root).len());
        match matched {
            Some(d)
                if d.info.kind == DriveKind::Internal || d.status != DriveStatus::NotScanned =>
            {
                None
            }
            Some(d) => {
                let label = if d.info.label.is_empty() {
                    d.letter()
                } else {
                    format!("{} {}", d.letter(), d.info.label)
                };
                Some((Some(label), Some(d.info.kind)))
            }
            None => Some((None, None)),
        }
    }

    /// Reuse cached `DriveState.tree` data only as an immediate preview when
    /// the folder is already above 1 MiB.
    fn cached_preview(&self, path: &Path) -> Option<DirNode> {
        let d = self
            .drives
            .iter()
            .filter(|d| is_within(path, &d.info.root))
            .max_by_key(|d| platform::norm(&d.info.root).len())?;
        let rel = platform::rel_comps(path, &d.info.root);
        let node = if rel.is_empty() {
            Some(&d.tree)
        } else {
            node_at(&d.tree, &rel)
        }?;
        (node.bytes >= 1024 * 1024).then(|| node.clone())
    }

    /// Open `raw_path` in the in-place *Inspected folder* card. Cancels any
    /// previous inspection walk and frees its temporary `DirNode`.
    fn open_inspect(&mut self, raw_path: PathBuf, confirmed: bool) {
        self.inspected = None;
        let path = platform::normalize_inspect_path(&raw_path);
        if !confirmed {
            if let Some((drive_label, drive_kind)) = self.drive_needs_consent(&path) {
                self.inspected = Some(InspectedFolder {
                    root_path: path,
                    rel_path: vec![],
                    show_all: false,
                    stage: InspectStage::NeedConsent {
                        drive_label,
                        drive_kind,
                    },
                    cache: None,
                });
                return;
            }
        }
        // Check from the root down. Looking up the leaf first would follow
        // a junction in an ancestor before we had a chance to refuse it.
        let kind = if !path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            platform::PathKind::Unreadable(
                "Choose an absolute path without parent traversal.".into(),
            )
        } else {
            let mut kind = platform::PathKind::Dir;
            for entry in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
                kind = platform::inspect_path_kind(entry);
                if !matches!(kind, platform::PathKind::Dir) {
                    break;
                }
            }
            kind
        };
        let stage = match kind {
            platform::PathKind::Link => InspectStage::Link,
            platform::PathKind::File(size) => InspectStage::File { size },
            platform::PathKind::NotFound => InspectStage::Error("That folder wasn't found.".into()),
            platform::PathKind::Unreadable(e) => {
                InspectStage::Error(format!("Couldn't open that folder: {e}"))
            }
            platform::PathKind::Dir => {
                let preview = self.cached_preview(&path);
                let cancel = Arc::new(AtomicBool::new(false));
                let counters = Arc::new(walk::Counters::default());
                let c_flag = cancel.clone();
                let c_cnt = counters.clone();
                let walk_path = path.clone();
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                let repaint = repaint_window();
                match std::thread::Builder::new()
                    .name("mopper-inspect".into())
                    .spawn(move || {
                        let w = walk::Walker {
                            cancel: &c_flag,
                            counters: &c_cnt,
                            keep_min: 0,
                            max_depth: usize::MAX,
                            older_than: 0,
                            denied: None,
                        };
                        let node = w.walk(&walk_path, name);
                        let big_files = if c_flag.load(Relaxed) {
                            Vec::new()
                        } else {
                            top_direct_files(&walk_path)
                        };
                        repaint();
                        (node, big_files)
                    }) {
                    Ok(handle) => InspectStage::Measuring {
                        preview,
                        walk: InspectWalk {
                            handle: Some(handle),
                            cancel,
                            counters,
                        },
                    },
                    Err(e) => {
                        InspectStage::Error(format!("Couldn't start measuring that folder: {e}"))
                    }
                }
            }
        };
        self.inspected = Some(InspectedFolder {
            root_path: path,
            rel_path: vec![],
            show_all: false,
            stage,
            cache: None,
        });
    }

    fn close_inspect(&mut self) {
        // Dropping `InspectWalk` sets its cancel flag and frees any `DirNode`.
        self.inspected = None;
    }

    fn navigate_breadcrumb(&mut self, target: PathBuf) {
        let target = platform::normalize_inspect_path(&target);
        if let Some(insp) = self.inspected.as_mut() {
            if is_within(&target, &insp.root_path)
                && matches!(
                    insp.stage,
                    InspectStage::Ready { .. }
                        | InspectStage::Measuring {
                            preview: Some(_),
                            ..
                        }
                )
            {
                insp.rel_path = platform::rel_comps(&target, &insp.root_path);
                insp.show_all = false;
                insp.cache = None;
                insp.refresh_big_files();
                return;
            }
        }
        self.open_inspect(target, false);
    }

    fn start_pick_folder(&mut self) {
        if self.picker.is_some() {
            return;
        }
        let pick = self.pick_fn;
        let repaint = repaint_window();
        if let Ok(h) = std::thread::Builder::new()
            .name("mopper-pick".into())
            .spawn(move || {
                let chosen = pick();
                repaint();
                chosen
            })
        {
            self.picker = Some(h);
        }
    }

    /// Poll the non-blocking folder picker and `mopper-inspect` thread.
    /// Returns `Some(Duration)` only while a walk is actively running so idle
    /// repaints stay at zero.
    fn poll_inspect(&mut self) -> Option<Duration> {
        if self.picker.as_ref().is_some_and(|h| h.is_finished()) {
            if let Some(h) = self.picker.take() {
                if let Ok(Some(path)) = h.join() {
                    self.open_inspect(path, false);
                }
            }
        }
        let finished = matches!(
            &self.inspected,
            Some(InspectedFolder { stage: InspectStage::Measuring { walk, .. }, .. })
                if walk.handle.as_ref().is_some_and(|h| h.is_finished())
        );
        if finished {
            if let Some(insp) = self.inspected.as_mut() {
                let old = std::mem::replace(&mut insp.stage, InspectStage::Error(String::new()));
                if let InspectStage::Measuring { mut walk, .. } = old {
                    insp.stage = match walk.handle.take().map(|h| h.join()) {
                        Some(Ok((root_node, big_files))) => InspectStage::Ready {
                            root_node,
                            big_files,
                        },
                        _ => InspectStage::Error(
                            "Measuring that folder stopped unexpectedly.".into(),
                        ),
                    };
                }
            }
            return None;
        }
        if self.inspected.as_ref().is_some_and(|i| i.is_measuring()) {
            Some(Duration::from_millis(250))
        } else {
            None
        }
    }

    fn motion(&self) -> Motion {
        Motion::new(self.reduced_motion)
    }

    /// True while a scan, clean, administrator retry, or uninstall wait is active.
    fn is_active(&self) -> bool {
        self.scans_running > 0
            || self.restarting
            || self.scan.progress.drive.load(Relaxed) != usize::MAX
            || matches!(self.clean_state, CleanState::Running { .. })
            || self.retry.is_some()
            || self.uninstall_busy()
    }

    /// True while an operation is actively progressing inside Mopper (excluding
    /// passive `Stage::Waiting` on an external uninstaller window).
    fn is_actively_working(&self) -> bool {
        self.scans_running > 0
            || self.restarting
            || self.scan.progress.drive.load(Relaxed) != usize::MAX
            || matches!(self.clean_state, CleanState::Running { .. })
            || self.retry.is_some()
            || matches!(
                self.uninstall.as_ref().map(|j| &j.stage),
                Some(Stage::Starting(_) | Stage::Looking(_))
            )
    }

    /// True unless the root viewport is explicitly unfocused, minimized, or
    /// occluded. `None` fields are treated as visible and focused so headless
    /// test harnesses and platforms without occlusion reporting still work.
    fn viewport_focused_and_visible(&self, ctx: &egui::Context) -> bool {
        ctx.input(|i| {
            let vp = i.viewport();
            let unfocused = !i.focused || vp.focused == Some(false);
            let hidden = vp.minimized == Some(true) || vp.occluded == Some(true);
            !unfocused && !hidden
        })
    }

    /// Whether the active progress edge should animate its moving sweep rather
    /// than rendering the calm static hairline.
    fn sweep_animated(&self, ctx: &egui::Context) -> bool {
        self.motion().sweep_enabled()
            && self.viewport_focused_and_visible(ctx)
            && self.is_actively_working()
    }

    /// Active progress cue opacity (`0.0..=1.0`) and normalized sweep phase.
    fn active_sweep(&self, ctx: &egui::Context) -> (f32, f32) {
        let fade_s = if self.viewport_focused_and_visible(ctx) {
            self.motion().projection_fade()
        } else {
            0.0
        };
        let alpha = motion::animate_bool(
            ctx,
            Id::unique("mopper_active_sweep"),
            self.is_active(),
            fade_s,
        );
        let phase = motion::sweep_phase(ctx, motion::SWEEP_CYCLE_S);
        (alpha, phase)
    }

    /// Why *Scan again* is currently unavailable, if anything blocks it.
    fn scan_again_blocker(&self) -> Option<&'static str> {
        if self.restarting || self.scans_running > 0 {
            Some("Available once the scan that's running finishes.")
        } else if matches!(self.clean_state, CleanState::Running { .. }) {
            Some("Available once the cleaning that's running finishes.")
        } else if matches!(self.clean_state, CleanState::Confirm) {
            Some("Cancel or confirm the pending cleanup first.")
        } else if self.retry.is_some() {
            Some("Available once measuring as administrator finishes.")
        } else if self.uninstall_busy() {
            Some("Available once the app being uninstalled is done.")
        } else {
            None
        }
    }

    /// Why Clean or Recycle is currently blocked by another background operation.
    fn clean_blocker(&self) -> Option<&'static str> {
        if matches!(self.clean_state, CleanState::Running { .. }) {
            Some("Available once the cleaning that's running finishes.")
        } else if self.retry.is_some() {
            Some("Available once measuring as administrator finishes.")
        } else if self.uninstall_busy() {
            Some("Available once the app being uninstalled is done.")
        } else {
            None
        }
    }

    /// Nothing is being scanned, cleaned, retried or uninstalled, so a new scan can start.
    fn can_scan_again(&self) -> bool {
        self.scan_again_blocker().is_none()
    }

    /// Cooperatively stop the active scan pass.
    fn stop_scan(&mut self) {
        if self.scans_running > 0 && !self.restarting && !self.stopping_scan {
            self.stopping_scan = true;
            self.scan.stop();
        }
    }

    fn is_copied(&self, key: &str) -> bool {
        self.copied
            .as_ref()
            .is_some_and(|(k, at)| k == key && at.elapsed() < COPIED_FOR)
    }

    /// The folders *Retry as administrator* measures (decision 20): every
    /// folder Windows refused outright, on the scanned drives and in rows
    /// Mopper never cleans. A row Mopper cleans keeps the size it can clean:
    /// it cleans without administrator rights, so what only an
    /// administrator can read wouldn't be cleaned; its receipt says so.
    fn retry_jobs(&self) -> Vec<RetryJob> {
        let mut v: Vec<RetryJob> = Vec::new();
        let mut by_key: std::collections::HashMap<(&Path, u64), usize> =
            std::collections::HashMap::new();
        fn add<'a>(
            v: &mut Vec<RetryJob>,
            by_key: &mut std::collections::HashMap<(&'a Path, u64), usize>,
            path: &'a Path,
            older_than: u64,
            t: RetryTarget,
        ) {
            match by_key.entry((path, older_than)) {
                std::collections::hash_map::Entry::Occupied(e) => {
                    v[*e.get()].targets.push(t);
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(v.len());
                    v.push(RetryJob {
                        job: elevated::Job {
                            path: path.to_path_buf(),
                            older_than,
                        },
                        targets: vec![t],
                    });
                }
            }
        }
        for (i, d) in self.drives.iter().enumerate() {
            for p in &d.denied {
                add(&mut v, &mut by_key, p, 0, RetryTarget::Drive(i));
            }
        }
        let now = (self.clock)();
        for (i, f) in self
            .findings
            .iter()
            .enumerate()
            .filter(|(_, f)| f.hold().is_some())
        {
            let older_than = f.scope.cutoff_at(now);
            for p in &f.denied {
                add(&mut v, &mut by_key, p, older_than, RetryTarget::Finding(i));
            }
        }
        v
    }

    /// Nothing else is running and there is something to measure.
    fn can_retry(&self) -> bool {
        self.can_elevate
            && self.retry.is_none()
            && self.scans_running == 0
            && !self.restarting
            && matches!(self.clean_state, CleanState::Idle)
            && (self.drives.iter().any(|d| !d.denied.is_empty())
                || self
                    .findings
                    .iter()
                    .any(|f| f.hold().is_some() && !f.denied.is_empty()))
    }

    fn start_retry(&mut self) {
        if !self.can_retry() {
            return;
        }
        let jobs = self.retry_jobs();
        let count = jobs.len();
        let list: Vec<elevated::Job> = jobs.iter().map(|j| j.job.clone()).collect();
        let measure = self.retry_fn;
        let cancel = elevated::RetryCancel::new();
        let cancel_worker = cancel.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = crate::UI_CTX.get().cloned();
        let spawned = std::thread::Builder::new()
            .name("mopper-retry".into())
            .spawn(move || {
                let r = measure(&list, &cancel_worker, &mut |idx, m| {
                    let _ = tx.send((idx, m));
                    if let Some(c) = &ctx {
                        c.request_repaint();
                    }
                });
                if let Some(c) = &ctx {
                    c.request_repaint();
                }
                r
            });
        match spawned {
            Ok(handle) => {
                self.retry = Some(RetryState {
                    handle: Some(handle),
                    jobs,
                    rx,
                    results: vec![None; count],
                    done: 0,
                    cancel,
                    cancelling: false,
                });
                self.retry_note = None;
            }
            Err(e) => {
                self.retry_note = Some(format!(
                "Mopper couldn't start measuring ({e}). Sizes marked ≥ are still at least that."
            ))
            }
        }
    }

    fn drain_retry(&mut self) {
        let Some(r) = &mut self.retry else { return };
        while let Ok((idx, m)) = r.rx.try_recv() {
            if let Some(slot) = r.results.get_mut(idx) {
                if slot.is_none() {
                    r.done += 1;
                }
                *slot = Some(m);
            }
        }
    }

    fn cancel_retry(&mut self) {
        if let Some(r) = &mut self.retry {
            r.cancel.cancel();
            r.cancelling = true;
        }
    }

    fn finish_retry(&mut self) {
        self.drain_retry();
        let Some(mut state) = self.retry.take() else {
            return;
        };
        let Some(handle) = state.handle.take() else {
            return;
        };
        let result = handle
            .join()
            .unwrap_or_else(|_| Err(elevated::Failure::Failed("it stopped unexpectedly".into())));
        while let Ok((idx, m)) = state.rx.try_recv() {
            if let Some(slot) = state.results.get_mut(idx) {
                if slot.is_none() {
                    state.done += 1;
                }
                *slot = Some(m);
            }
        }
        let jobs = std::mem::take(&mut state.jobs);
        let results = std::mem::take(&mut state.results);
        let total = jobs.len();
        let applied = match &result {
            Ok(n) => *n == total && results.iter().all(Option::is_some),
            Err(
                elevated::Failure::Cancelled
                | elevated::Failure::TimedOut
                | elevated::Failure::Failed(_),
            ) => state.done > 0,
            Err(elevated::Failure::Declined) => false,
        };
        self.retry_note = Some(match result {
            Ok(completed) if completed == total && results.iter().all(Option::is_some) => {
                let all: Vec<elevated::Measured> = results.into_iter().map(Option::unwrap).collect();
                self.apply_retry(&jobs, &all)
            }
            Ok(_) => "Mopper couldn't measure as administrator: the answer didn't match the question. Sizes marked ≥ are still at least that.".into(),
            Err(elevated::Failure::Declined) => "Windows didn't get permission, so nothing was measured. Sizes marked ≥ are still at least that.".into(),
            Err(elevated::Failure::Cancelled) => self.apply_retry_partial(&jobs, &results, "Cancelled measuring as administrator"),
            Err(elevated::Failure::TimedOut) => self.apply_retry_partial(&jobs, &results, "Measuring as administrator timed out"),
            Err(elevated::Failure::Failed(e)) => {
                if state.done > 0 {
                    let prefix = format!("Measuring as administrator stopped early ({e})");
                    self.apply_retry_partial(&jobs, &results, &prefix)
                } else {
                    format!("Mopper couldn't measure as administrator: {e}. Sizes marked ≥ are still at least that.")
                }
            }
        });
        if applied {
            self.remember();
        }
    }

    /// Applies completed elevated retry measurements to drives and findings,
    /// returning `(completed, read, added, still)`.
    fn apply_retry_entries<'a>(
        &mut self,
        jobs: &[RetryJob],
        results: impl IntoIterator<Item = Option<&'a elevated::Measured>>,
    ) -> (usize, u64, u64, u64) {
        // A folder can be asked for twice, with different age limits (a row
        // counting only old files, and its drive counting everything). The
        // note counts each folder once, as its drive counts it.
        let on_drive = |j: &RetryJob| j.targets.iter().any(|t| matches!(t, RetryTarget::Drive(_)));
        let drive_paths: std::collections::HashSet<&PathBuf> = jobs
            .iter()
            .filter(|j| on_drive(j))
            .map(|j| &j.job.path)
            .collect();
        // `read`: folders an administrator could list. `still`: folders even
        // an administrator couldn't (some are SYSTEM's alone), the asked-for
        // folder itself or folders inside it.
        let (mut completed, mut read, mut added, mut still) = (0usize, 0u64, 0u64, 0u64);
        let mut drive_done: std::collections::HashMap<usize, std::collections::HashSet<&Path>> =
            std::collections::HashMap::new();
        let mut finding_done: std::collections::HashMap<usize, std::collections::HashSet<&Path>> =
            std::collections::HashMap::new();
        for (j, opt) in jobs.iter().zip(results) {
            let Some(m) = opt else { continue };
            completed += 1;
            if on_drive(j) || !drive_paths.contains(&j.job.path) {
                let got = m.listed || m.files > 0;
                read += got as u64;
                added += m.bytes;
                still += m.unreadable.max(!got as u32) as u64;
            }
            for t in &j.targets {
                match *t {
                    RetryTarget::Drive(i) => {
                        if let Some(d) = self.drives.get_mut(i) {
                            add_measured_unsorted(&mut d.tree, &d.info.root, &j.job.path, m);
                            drive_done
                                .entry(i)
                                .or_default()
                                .insert(j.job.path.as_path());
                        }
                    }
                    RetryTarget::Finding(i) => {
                        if let Some(f) = self.findings.get_mut(i) {
                            f.bytes += m.bytes;
                            f.files += m.files;
                            f.newest = f.newest.max(m.newest);
                            f.unreadable = (f.unreadable + m.unreadable).saturating_sub(1);
                            finding_done
                                .entry(i)
                                .or_default()
                                .insert(j.job.path.as_path());
                        }
                    }
                }
            }
        }
        for (i, done) in drive_done {
            if let Some(d) = self.drives.get_mut(i) {
                d.denied.retain(|p| !done.contains(p.as_path()));
                sort_dir_tree(&mut d.tree);
            }
        }
        for (i, done) in finding_done {
            if let Some(f) = self.findings.get_mut(i) {
                f.denied.retain(|p| !done.contains(p.as_path()));
            }
        }
        (completed, read, added, still)
    }

    /// Applies any completed folder measurements from a cancelled or timed-out
    /// retry, leaving unmeasured folders in `denied` so `≥` bounds stay accurate.
    fn apply_retry_partial(
        &mut self,
        jobs: &[RetryJob],
        results: &[Option<elevated::Measured>],
        prefix: &str,
    ) -> String {
        let (completed, read, added, _) =
            self.apply_retry_entries(jobs, results.iter().map(Option::as_ref));
        if completed == 0 {
            return format!("{prefix}. Sizes marked ≥ are still at least that.");
        }
        let of = format!(
            "{completed} of {} {}",
            jobs.len(),
            if jobs.len() == 1 { "folder" } else { "folders" }
        );
        if read == 0 {
            format!("{prefix} after {of}. Sizes marked ≥ are still at least that.")
        } else {
            format!("{prefix} after {of}: added {} from completed folders. Remaining sizes marked ≥ are still at least that.", amount(added))
        }
    }

    /// Adds what the administrator could read: to the drive's folders and
    /// to rows Mopper never cleans. Returns what to tell the user.
    fn apply_retry(&mut self, jobs: &[RetryJob], results: &[elevated::Measured]) -> String {
        let (_, read, added, still) = self.apply_retry_entries(jobs, results.iter().map(Some));
        self.backfill_app_sizes();
        let refused = plural(still, "folder", "folders");
        if read == 0 {
            return format!("Even as administrator, Windows didn't let Mopper read {refused}, so nothing more was measured.");
        }
        let mut note = format!(
            "Measured {} as administrator: {} more.",
            plural(read, "folder", "folders"),
            amount(added)
        );
        if still > 0 {
            note.push_str(&format!(" Even then, Windows didn't let Mopper read {refused}, so sizes marked ≥ may still be larger."));
        }
        note
    }

    /// Starts the scan over. Everything the window knows from the last scan
    /// is dropped: rows, sizes, drives, what cleaning did and what was
    /// included. Drives that wait for *Scan* wait again (decision 7): a
    /// drive letter alone doesn't say it is the same drive.
    fn scan_again(&mut self) {
        if !self.can_scan_again() {
            return;
        }
        self.reselect = self.drives.get(self.drive_sel).map(|d| d.info.root.clone());
        self.drives.clear();
        self.findings.clear();
        self.finding_drive.clear();
        self.checked.clear();
        self.order = [vec![], vec![]];
        self.apps.clear();
        self.apps_loaded = false;
        self.folder_explanations.clear();
        self.folder_explanations_apps_loaded = false;
        if let Some(insp) = self.inspected.as_mut() {
            insp.cache = None;
        }
        self.phase = "Starting".into();
        self.auto_done = false;
        self.open_row = None;
        self.scroll_to_row = None;
        self.open_kept = false;
        self.include_personal.clear();
        self.open_folder.clear();
        self.largest_all = false;
        self.folder_children_all.clear();
        self.show_more = [false, false];
        self.outcome.clear();
        self.last_clean = None;
        self.unlisted.clear();
        self.retry_note = None;
        self.copied = None;
        self.history.changes.clear();
        self.history.kept_keys.clear();
        self.history.recorded_once = false;
        self.history.skipped.clear();
        self.history.open = false;
        self.history.save_error = None;
        self.history.note = None;
        if let Some(PendingOp::Save(p) | PendingOp::RetryOn(p)) = &mut self.history.pending {
            p.keys.clear();
            p.changes.clear();
        }
        self.apps_open = false;
        self.apps_all = false;
        self.apps_view.clear();
        self.apps_view_rev = self.apps_view_rev.wrapping_add(1);
        self.apps_query.clear();
        self.apps_sort = AppSort::Largest;
        self.apps_sizes_updated = false;
        self.visible_apps_cache = None;
        self.uninstall = None;
        self.scans_running = 1;
        self.scan_stopped = false;
        self.stopping_scan = false;
        match self.scan.commands.send(Command::Rescan) {
            Ok(()) => self.restarting = true,
            // The scanner thread has stopped (it only does when Mopper
            // closes, or if it failed): start a new one.
            Err(_) => self.scan = crate::scanner::start(repaint_window()),
        }
    }

    fn drain_events(&mut self) {
        while let Ok(e) = self.scan.events.try_recv() {
            if self.restarting {
                self.restarting = !matches!(e, ScanEvent::Restarted);
                continue;
            }
            match e {
                ScanEvent::Drives(ds) => {
                    self.bin_after_clean.clear();
                    self.drives = ds
                        .into_iter()
                        .map(|info| DriveState {
                            status: if info.kind == DriveKind::Internal {
                                DriveStatus::Queued
                            } else {
                                DriveStatus::NotScanned
                            },
                            tree: DirNode {
                                name: info.root.display().to_string(),
                                ..Default::default()
                            },
                            root_files: vec![],
                            info,
                            denied: vec![],
                        })
                        .collect();
                    if let Some(root) = self.reselect.take() {
                        self.drive_sel = self
                            .drives
                            .iter()
                            .position(|d| d.info.root == root)
                            .unwrap_or(0);
                    }
                    self.finding_drive = self.findings.iter().map(|f| self.drive_of(f)).collect();
                    for row in &mut self.apps_view {
                        row.drive_idx = row
                            .own_folder
                            .as_deref()
                            .and_then(|own| app_drive_index(&self.drives, own));
                    }
                    self.apps_view_rev = self.apps_view_rev.wrapping_add(1);
                    self.visible_apps_cache = None;
                }
                ScanEvent::Phase(p) => self.phase = p,
                ScanEvent::Finding(f) => {
                    let drive = self.drive_of(&f);
                    if self.finding_drive.len() < self.findings.len() {
                        self.finding_drive =
                            self.findings.iter().map(|g| self.drive_of(g)).collect();
                    }
                    self.checked.push(f.default_selected());
                    self.outcome.push(None);
                    self.finding_drive.push(drive);
                    self.order[f.group as usize].push(self.findings.len());
                    self.findings.push(*f);
                }
                ScanEvent::InstalledApps(a) => {
                    self.apps = a;
                    self.apps_loaded = true;
                    self.folder_explanations.clear();
                    self.folder_explanations_apps_loaded = true;
                    if let Some(insp) = self.inspected.as_mut() {
                        insp.cache = None;
                    }
                }
                ScanEvent::DriveRootFiles {
                    drive,
                    files,
                    bytes,
                } => {
                    if let Some(d) = self.drives.get_mut(drive) {
                        d.status = DriveStatus::Scanning(Instant::now());
                        d.tree.bytes += bytes;
                        d.tree.files += files.len() as u64;
                        d.tree.other_bytes += bytes;
                        d.root_files = files;
                    }
                }
                ScanEvent::DriveChild { drive, node } => {
                    if let Some(d) = self.drives.get_mut(drive) {
                        d.tree.bytes += node.bytes;
                        d.tree.files += node.files;
                        d.tree.unreadable += node.unreadable;
                        d.tree.children.push(node);
                        d.tree.children.sort_by_key(|a| std::cmp::Reverse(a.bytes));
                    }
                }
                ScanEvent::RecycleBin { drive, bytes } => {
                    if let Some(d) = self.drives.get_mut(drive) {
                        // A clean's newer reading wins over a first-pass one
                        // that was started before it.
                        if !self.bin_after_clean.contains(&d.info.root) {
                            d.info.recycle_bin = bytes;
                        }
                    }
                }
                ScanEvent::DriveInfo {
                    drive,
                    label,
                    total,
                    free,
                } => {
                    if let Some(d) = self.drives.get_mut(drive) {
                        d.info.label = label;
                        d.info.total = total;
                        d.info.free = free;
                    }
                }
                ScanEvent::DriveDone {
                    drive,
                    seconds,
                    denied,
                    ..
                } => {
                    if let Some(d) = self.drives.get_mut(drive) {
                        d.status = DriveStatus::Done(seconds);
                        d.denied = denied;
                    }
                    self.backfill_app_sizes();
                }
                ScanEvent::DriveFailed { drive, reason } => {
                    if let Some(d) = self.drives.get_mut(drive) {
                        d.status = DriveStatus::Failed(reason);
                    }
                }
                ScanEvent::Unlisted(u) => self.unlisted = u,
                ScanEvent::Done => {
                    self.auto_done = true;
                    self.scans_running = self.scans_running.saturating_sub(1);
                    if self.scans_running == 0 {
                        self.stopping_scan = false;
                    }
                    self.phase = "Scan complete".into();
                    self.remember();
                }
                ScanEvent::Stopped => {
                    self.scans_running = self.scans_running.saturating_sub(1);
                    for d in &mut self.drives {
                        if matches!(d.status, DriveStatus::Scanning(_) | DriveStatus::Queued) {
                            d.status = DriveStatus::Stopped;
                        }
                    }
                    self.scan_stopped = true;
                    if self.scans_running == 0 {
                        self.stopping_scan = false;
                        self.phase = "Scan stopped".into();
                    }
                }
                // Only expected while restarting, where it is handled above.
                ScanEvent::Restarted => {}
            }
        }
    }

    /// Which drive a finding lives on. Falls back to the first drive (the
    /// Linux dev setup scans a folder that is not a real drive).
    fn drive_of(&self, f: &Finding) -> usize {
        let p = &f.paths[0];
        self.drives
            .iter()
            .position(|d| is_within(p, &d.info.root))
            .unwrap_or(0)
    }

    /// Cached drive index for finding `i`, falling back to `drive_of` if a
    /// test mutated `findings` directly.
    fn finding_drive_of(&self, i: usize) -> usize {
        self.finding_drive
            .get(i)
            .copied()
            .unwrap_or_else(|| self.drive_of(&self.findings[i]))
    }

    fn on_drive_iter(&self, g: Group) -> impl Iterator<Item = usize> + '_ {
        self.order[g as usize]
            .iter()
            .copied()
            .filter(|&i| self.finding_drive_of(i) == self.drive_sel)
    }

    fn on_drive(&self, g: Group) -> Vec<usize> {
        self.on_drive_iter(g).collect()
    }

    /// Whether finding `i` can currently be ticked: its rule allows selection
    /// and it has not already been cleaned in this session.
    fn is_row_selectable(&self, i: usize) -> bool {
        self.findings.get(i).is_some_and(Finding::selectable)
            && !matches!(self.outcome.get(i), Some(Some(Ok(_))))
    }

    /// The ticked findings on the selected drive.
    fn selection(&self) -> Sel {
        let mut s = Sel::default();
        for (i, f) in self.findings.iter().enumerate() {
            if !self.in_clean_selection(i)
                || !self.is_row_selectable(i)
                || self.finding_drive_of(i) != self.drive_sel
            {
                continue;
            }
            let (all, can) = match f.action {
                Action::DeleteNow => (&mut s.now, &mut s.can_now),
                Action::Recycle => (&mut s.rec, &mut s.can_rec),
            };
            *all += self.reclaimable(i);
            if f.cleanable() {
                *can += self.reclaimable(i);
            }
        }
        s
    }

    /// Personal data in finding `i` that stays where it is.
    fn kept(&self, i: usize) -> u64 {
        self.findings[i]
            .personal
            .iter()
            .enumerate()
            .filter(|(k, _)| !self.include_personal.contains(&(i, *k)))
            .map(|(_, p)| p.bytes)
            .sum()
    }

    /// What cleaning finding `i` would touch: all of it except kept data.
    fn reclaimable(&self, i: usize) -> u64 {
        self.findings[i].bytes.saturating_sub(self.kept(i))
    }

    /// Finding `i` as it will be cleaned: personal data you included is no
    /// longer listed as kept, so it goes with the rest.
    fn to_clean(&self, i: usize) -> Finding {
        let mut f = self.findings[i].clone();
        let mut k = 0;
        f.personal.retain(|_| {
            let keep = !self.include_personal.contains(&(i, k));
            k += 1;
            keep
        });
        f
    }

    /// Ticked findings on the selected drive that this build can clean.
    fn in_clean_selection(&self, i: usize) -> bool {
        if let (CleanState::Confirm, Some(row)) = (&self.clean_state, self.retry_only) {
            return row == i;
        }
        self.checked[i]
    }

    fn cleanable_selection(&self) -> Vec<usize> {
        (0..self.findings.len())
            .filter(|&i| {
                self.in_clean_selection(i)
                    && self.is_row_selectable(i)
                    && self.findings[i].cleanable()
                    && self.finding_drive_of(i) == self.drive_sel
            })
            .collect()
    }

    /// What finding `i` keeps, in words: the one kind of personal data
    /// kept, or "Personal data" for several. None when nothing is kept.
    fn kept_label(&self, i: usize) -> Option<String> {
        let mut labels = self.findings[i]
            .personal
            .iter()
            .enumerate()
            .filter(|(k, _)| !self.include_personal.contains(&(i, *k)))
            .map(|(_, p)| p.label.as_str());
        let first = labels.next()?;
        Some(if labels.all(|l| l == first) {
            first.to_string()
        } else {
            "Personal data".into()
        })
    }

    fn start_cleaning(&mut self) {
        let selection = self.cleanable_selection();
        self.start_cleaning_these(selection);
    }

    /// Cleans these findings (the dock's selection, or what an uninstalled
    /// app left) on the cleaner thread.
    fn start_cleaning_these(&mut self, which: Vec<usize>) {
        let jobs: Vec<(usize, Finding)> =
            which.into_iter().map(|i| (i, self.to_clean(i))).collect();
        let drive = jobs
            .first()
            .map_or(self.drive_sel, |(i, _)| self.finding_drive_of(*i));
        let Some(root) = self.drives.get(drive).map(|d| d.info.root.clone()) else {
            return;
        };
        if jobs.is_empty() {
            self.clean_state = CleanState::Idle;
            return;
        }
        let dirs = self.dirs.clone();
        let ctx = crate::UI_CTX.get().cloned();
        let logs: Vec<(usize, CleanLog)> =
            jobs.iter().map(|j| (j.0, CleanLog::default())).collect();
        let theirs: Vec<CleanLog> = logs.iter().map(|l| l.1.clone()).collect();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = cancel.clone();
        let spawned = std::thread::Builder::new()
            .name("mopper-clean".into())
            .spawn(move || {
                let mut batch = clean::CleanBatch::new();
                let mut outcomes: Vec<(usize, Result<Receipt, CleanError>)> =
                    Vec::with_capacity(jobs.len());
                for ((i, f), log) in jobs.into_iter().zip(theirs) {
                    if cancel_worker.load(Relaxed) {
                        break;
                    }
                    outcomes.push((
                        i,
                        batch
                            .clean_logged(&f, &dirs, &root, &log, &cancel_worker)
                            .map_err(CleanError::Refused),
                    ));
                }
                let recycled = outcomes
                    .iter()
                    .any(|(_, r)| r.as_ref().is_ok_and(|r| !r.recycled.is_empty()));
                let bin = recycled.then(|| platform::recycle_bin(&root));
                if let Some(c) = ctx {
                    c.request_repaint();
                }
                CleanResult {
                    outcomes,
                    bin,
                    stopped: cancel_worker.load(Relaxed),
                }
            });
        match spawned {
            Ok(handle) => {
                self.clean_state = CleanState::Running {
                    handle: Some(handle),
                    logs,
                    cancel,
                    stopping: false,
                }
            }
            Err(e) => {
                self.clean_state = CleanState::Idle;
                let first_issue = logs.first().map(|&(i, _)| i);
                self.last_clean = Some(Cleaned {
                    drive: self.drive_sel,
                    refused: 1,
                    first_issue,
                    ..Default::default()
                });
                if let Some(&(i, _)) = logs.first() {
                    self.outcome[i] = Some(Err(CleanError::SpawnFailed(e.to_string())));
                }
            }
        }
    }

    fn finish_cleaning(&mut self) {
        let mut state = std::mem::replace(&mut self.clean_state, CleanState::Idle);
        let CleanState::Running { handle, logs, .. } = &mut state else {
            return;
        };
        let logs = std::mem::take(logs);
        let Some(handle) = handle.take() else {
            return;
        };
        let Ok(result) = handle.join() else {
            self.after_stop(&logs);
            return;
        };
        let mut sum = Cleaned {
            drive: self.drive_sel,
            stopped: result.stopped,
            ..Default::default()
        };
        // Only a run that actually left one of the panel's own rows undone
        // counts as stopped for the leftover panel: a Stop that lands after the
        // panel's last folder finished, or while an unrelated dock finding is
        // being cleaned, must not report "Stopped partway".
        let finished: Vec<(usize, bool)> = result
            .outcomes
            .iter()
            .map(|(i, r)| (*i, r.as_ref().is_ok_and(|r| r.stopped)))
            .collect();
        let partial = match self.uninstall.as_ref() {
            Some(UninstallJob {
                stage: Stage::Found { rows, .. },
                ..
            }) => logs.iter().filter(|(i, _)| rows.contains(i)).any(|(i, _)| {
                finished
                    .iter()
                    .find(|(j, _)| j == i)
                    .is_none_or(|(_, stopped)| *stopped)
            }),
            _ => false,
        };
        let mut first_refused: Option<usize> = None;
        let mut first_problem: Option<usize> = None;
        let mut cleaned = Vec::new();
        for (i, res) in result.outcomes {
            match &res {
                Ok(r) => {
                    cleaned.push((i, self.findings[i].bytes));
                    let d = self.after_clean(i, r);
                    if let Some(dr) = self.drives.get_mut(d) {
                        // Move by the measured change, so the tank and "free" stay
                        // consistent with the reading taken at scan time.
                        // Recycling frees nothing until the Bin is emptied.
                        let gained = r.free_gained().unwrap_or(r.deleted.bytes as i64);
                        dr.info.free = (dr.info.free as i64 + gained).max(0) as u64;
                    }
                    sum.drive = d;
                    sum.deleted += r.deleted.bytes;
                    sum.recycled += r.recycled.bytes;
                    sum.left += r.left().0;
                    sum.problems += r.problems.len();
                    if r.stopped {
                        sum.stopped = true;
                    }
                    if (r.left().0 > 0 || !r.problems.is_empty()) && first_problem.is_none() {
                        first_problem = Some(i);
                    }
                }
                Err(_) => {
                    sum.refused += 1;
                    if first_refused.is_none() {
                        first_refused = Some(i);
                    }
                }
            }
            self.outcome[i] = Some(res);
        }
        sum.first_issue = first_refused.or(first_problem);
        if let (Some(b), Some(dr)) = (result.bin, self.drives.get_mut(sum.drive)) {
            dr.info.recycle_bin = b;
            if !self.bin_after_clean.contains(&dr.info.root) {
                self.bin_after_clean.push(dr.info.root.clone());
            }
        }
        // Any run over the panel's rows, from the panel or from the dock,
        // replaces its stopped mark with this run's own result.
        self.set_leftovers_stopped(&logs, partial);
        self.last_clean = Some(sum);
        self.remember_cleaned(&cleaned);
    }

    /// A finding after cleaning: it loses exactly what was deleted or
    /// recycled, keeps its place (decision 12), and is unticked so a second
    /// click can't act on stale numbers. Returns its drive.
    fn after_clean(&mut self, i: usize, r: &Receipt) -> usize {
        let d = self.finding_drive_of(i);
        let f = &mut self.findings[i];
        f.bytes = f.bytes.saturating_sub(r.deleted.bytes + r.recycled.bytes);
        f.files = f.files.saturating_sub(r.deleted.files + r.recycled.files);
        let gone = |name: &str| r.deleted.has(name) || r.recycled.has(name);
        f.seen.retain(|s| !gone(&s.0));
        // Personal data that was included and is now gone is no longer here.
        f.personal
            .retain(|p| std::fs::symlink_metadata(&p.path).is_ok());
        self.include_personal.retain(|(j, _)| *j != i);
        if r.stopped {
            f.inside.retain(|s| !gone(&s.0));
        } else {
            f.inside = [&r.in_use, &r.denied, &r.changed, &r.no_bin]
                .iter()
                .flat_map(|t| t.names.iter().take(6))
                .take(6)
                .cloned()
                .collect();
        }
        self.checked[i] = false;
        d
    }

    /// The cleaner thread stopped partway (it panicked). Each finding it was
    /// given loses exactly what was logged as deleted or recycled and says it
    /// stopped. The dock says the same. Nothing else is assumed.
    fn after_stop(&mut self, logs: &[(usize, CleanLog)]) {
        let mut sum = Cleaned {
            drive: self.drive_sel,
            stopped: true,
            ..Default::default()
        };
        let cleaned: Vec<(usize, u64)> = logs
            .iter()
            .map(|(i, _)| (*i, self.findings[*i].bytes))
            .collect();
        for (i, log) in logs {
            let done = log.lock().unwrap_or_else(|p| p.into_inner()).clone();
            let r = Receipt::stopped_partway(self.findings[*i].bytes, done);
            let d = self.after_clean(*i, &r);
            if let Some(dr) = self.drives.get_mut(d) {
                dr.info.free = dr.info.free.saturating_add(r.deleted.bytes);
            }
            sum.deleted += r.deleted.bytes;
            sum.recycled += r.recycled.bytes;
            self.outcome[*i] = Some(Ok(r));
        }
        self.set_leftovers_stopped(logs, true);
        self.last_clean = Some(sum);
        self.remember_cleaned(&cleaned);
    }

    /// Sets `Stage::Found::stopped` to whether a clean run that targeted any
    /// row of the active leftover panel was stopped (or panicked) partway.
    fn set_leftovers_stopped(&mut self, logs: &[(usize, CleanLog)], value: bool) {
        if let Some(UninstallJob {
            stage: Stage::Found { rows, stopped, .. },
            ..
        }) = self.uninstall.as_mut()
        {
            if logs.iter().any(|(i, _)| rows.contains(i)) {
                *stopped = value;
            }
        }
    }

    /// What the cleaner was given, and its drive: the dock's selection, or
    /// what an uninstalled app left.
    fn cleaning(&self) -> Option<(u64, usize)> {
        let CleanState::Running { logs, .. } = &self.clean_state else {
            return None;
        };
        let first = logs
            .first()
            .map_or(self.drive_sel, |(i, _)| self.finding_drive_of(*i));
        Some((logs.iter().map(|(i, _)| self.reclaimable(*i)).sum(), first))
    }

    /// What the cleaner has logged so far, for the dock while it runs.
    fn progress(&self) -> (u64, u64) {
        let CleanState::Running { logs, .. } = &self.clean_state else {
            return (0, 0);
        };
        logs.iter().fold((0, 0), |(d, r), (_, l)| {
            let l = l.lock().unwrap_or_else(|p| p.into_inner());
            (d + l.deleted.bytes, r + l.recycled.bytes)
        })
    }

    // ----------------------------------------------------------- history --

    fn prepare_scan_measurements(
        &mut self,
        base: &history::History,
        extra_kept: &[String],
    ) -> Option<(history::History, Vec<String>, Vec<history::Change>)> {
        if !self.auto_done || self.scan_stopped {
            return None;
        }
        let now = (self.clock)();
        let scanned_drives: Vec<usize> = (0..self.drives.len())
            .filter(|i| self.drives[*i].scanned())
            .collect();
        let letters: Vec<String> = self.drives.iter().map(|d| d.letter()).collect();
        let views: Vec<history::DriveView> = self
            .drives
            .iter()
            .zip(letters)
            .map(|(d, letter)| history::DriveView {
                letter,
                root: &d.info.root,
                total: d.info.total,
                free: d.info.free,
                tree: &d.tree,
                scanned: d.scanned(),
            })
            .collect();
        let measured = history::measured(
            Some(&self.findings),
            &views,
            &scanned_drives,
            &self.dirs,
            now,
        );
        self.history.skipped = measured.skipped;
        self.history.recorded_once = true;
        let new_current: Vec<history::Current> = measured
            .current
            .into_iter()
            .filter(|c| {
                !self.history.kept_keys.contains(&c.size.key)
                    && !extra_kept.iter().any(|k| k == &c.size.key)
            })
            .collect();
        if new_current.is_empty() {
            return Some((base.clone(), Vec::new(), Vec::new()));
        }
        let new_changes = base.changes(&new_current, now, self.cal);
        let mut next = base.clone();
        next.record(now, self.cal, new_current.iter().map(|c| c.size.clone()));
        let keys = new_current.into_iter().map(|c| c.size.key).collect();
        Some((next, keys, new_changes))
    }

    fn take_pending_save(&mut self) -> Option<PendingSave> {
        match self.history.pending.take() {
            Some(PendingOp::Save(p) | PendingOp::RetryOn(p)) => Some(p),
            other => {
                self.history.pending = other;
                None
            }
        }
    }

    /// Puts this scan's complete sizes in the history, tracking recorded keys
    /// per scan session so *Retry as administrator* or scanning another drive
    /// can add newly complete measurements without duplicating comparisons.
    fn remember(&mut self) {
        if self.history.forget_pending {
            return;
        }
        let Some(dir) = self.history.dir.clone() else {
            return;
        };
        let history::Loaded::On(committed) = &self.history.state else {
            return;
        };
        let (base, extra_kept) = match &self.history.pending {
            Some(PendingOp::Save(p) | PendingOp::RetryOn(p)) => {
                (p.snapshot.clone(), p.keys.clone())
            }
            _ => (committed.clone(), Vec::new()),
        };
        let Some((next, keys, new_changes)) = self.prepare_scan_measurements(&base, &extra_kept)
        else {
            return;
        };
        if keys.is_empty() {
            return;
        }
        let mut pending = self.take_pending_save().unwrap_or(PendingSave {
            snapshot: next.clone(),
            from_off: false,
            kind: SaveKind::Scan,
            keys: Vec::new(),
            changes: Vec::new(),
            cleaned: Vec::new(),
            note_on_ok: None,
        });
        pending.snapshot = next.clone();
        if !pending.from_off {
            pending.kind = SaveKind::Scan;
        }
        pending.keys.extend(keys);
        pending.changes.extend(new_changes);
        self.history.op_gen += 1;
        let op_gen = self.history.op_gen;
        self.history.pending = Some(PendingOp::Save(pending));
        self.history.worker.enqueue(history::HistoryJob::Save {
            op_gen,
            dir,
            history: next,
        });
    }

    /// Notes what each cleaned finding had before and has left, so a later
    /// scan can say how much came back. `cleaned`: (finding, bytes before).
    fn remember_cleaned(&mut self, cleaned: &[(usize, u64)]) {
        if self.history.forget_pending {
            return;
        }
        let Some(dir) = self.history.dir.clone() else {
            return;
        };
        let history::Loaded::On(committed) = &self.history.state else {
            return;
        };
        let mut next = match &self.history.pending {
            Some(PendingOp::Save(p) | PendingOp::RetryOn(p)) => p.snapshot.clone(),
            _ => committed.clone(),
        };
        let now = (self.clock)();
        let mut recorded = Vec::new();
        let mut skipped = 0usize;
        for &(i, before) in cleaned {
            let f = &self.findings[i];
            // Like sizes, only complete measurements are kept.
            let Some((key, basis)) = history::key_of(f) else {
                continue;
            };
            if f.unreadable > 0 {
                skipped += 1;
                continue;
            }
            let entry = history::Cleaned {
                at: now,
                key,
                basis,
                before,
                left: f.bytes,
            };
            next.record_cleaned(now, self.cal, entry.clone());
            recorded.push((now, entry));
        }
        let skip_note = (skipped > 0).then(|| {
            if skipped == 1 {
                "1 cleaned item wasn't saved to history because Windows refused some subfolders inside it.".to_string()
            } else {
                format!("{skipped} cleaned items weren't saved to history because Windows refused some subfolders inside them.")
            }
        });
        if !recorded.is_empty() {
            let mut pending = self.take_pending_save().unwrap_or(PendingSave {
                snapshot: next.clone(),
                from_off: false,
                kind: SaveKind::Cleaned,
                keys: Vec::new(),
                changes: Vec::new(),
                cleaned: Vec::new(),
                note_on_ok: None,
            });
            pending.snapshot = next.clone();
            if !pending.from_off {
                pending.kind = SaveKind::Cleaned;
            }
            pending.cleaned.extend(recorded);
            if skip_note.is_some() {
                pending.note_on_ok = skip_note;
            }
            self.history.op_gen += 1;
            let op_gen = self.history.op_gen;
            self.history.pending = Some(PendingOp::Save(pending));
            self.history.worker.enqueue(history::HistoryJob::Save {
                op_gen,
                dir,
                history: next,
            });
        } else if let Some(msg) = skip_note {
            self.history.note = Some(msg);
        }
    }

    /// *Turn on history*: creates the file now (that click is the consent),
    /// and keeps this scan if it has finished.
    fn turn_history_on(&mut self) {
        if self.history.forget_pending {
            return;
        }
        let Some(dir) = self.history.dir.clone() else {
            return;
        };
        if !matches!(self.history.state, history::Loaded::Off) {
            return;
        }
        let h = history::History::new((self.clock)());
        let (next, keys, changes) =
            self.prepare_scan_measurements(&h, &[])
                .unwrap_or((h, Vec::new(), Vec::new()));
        self.history.state = history::Loaded::On(next.clone());
        self.history.save_error = None;
        self.history.note = None;
        self.history.op_gen += 1;
        let op_gen = self.history.op_gen;
        self.history.pending = Some(PendingOp::Save(PendingSave {
            snapshot: next.clone(),
            from_off: true,
            kind: SaveKind::TurnOn,
            keys,
            changes,
            cleaned: Vec::new(),
            note_on_ok: None,
        }));
        self.history.worker.enqueue(history::HistoryJob::Save {
            op_gen,
            dir,
            history: next,
        });
    }

    /// *Try again*: reloads `history.txt` and records the current scan if
    /// valid, or retries saving if a previous write failed (never overwriting
    /// an unreadable file, decision 19).
    fn retry_history(&mut self) {
        if self.history.forget_pending {
            self.forget_history();
            return;
        }
        let Some(dir) = self.history.dir.clone() else {
            return;
        };
        match &self.history.state {
            history::Loaded::Unreadable(_) => {
                self.history.op_gen += 1;
                let op_gen = self.history.op_gen;
                self.history.pending = Some(PendingOp::Load {
                    was_unreadable: true,
                });
                self.history
                    .worker
                    .enqueue(history::HistoryJob::LoadOrRetrySave {
                        op_gen,
                        dir,
                        pending_save: None,
                    });
            }
            history::Loaded::On(committed) => {
                let (base, extra_kept) = match &self.history.pending {
                    Some(PendingOp::Save(p) | PendingOp::RetryOn(p)) => {
                        (p.snapshot.clone(), p.keys.clone())
                    }
                    _ => (committed.clone(), Vec::new()),
                };
                let (next, keys, new_changes) = self
                    .prepare_scan_measurements(&base, &extra_kept)
                    .unwrap_or((base, Vec::new(), Vec::new()));
                let mut pending = self.take_pending_save().unwrap_or(PendingSave {
                    snapshot: next.clone(),
                    from_off: false,
                    kind: SaveKind::Retry,
                    keys: Vec::new(),
                    changes: Vec::new(),
                    cleaned: Vec::new(),
                    note_on_ok: None,
                });
                pending.snapshot = next.clone();
                if !pending.from_off {
                    pending.kind = SaveKind::Retry;
                }
                pending.keys.extend(keys);
                pending.changes.extend(new_changes);
                self.history.op_gen += 1;
                let op_gen = self.history.op_gen;
                self.history.pending = Some(PendingOp::RetryOn(pending));
                self.history
                    .worker
                    .enqueue(history::HistoryJob::LoadOrRetrySave {
                        op_gen,
                        dir,
                        pending_save: Some(next),
                    });
            }
            history::Loaded::Off => {
                self.history.op_gen += 1;
                let op_gen = self.history.op_gen;
                self.history.pending = Some(PendingOp::Load {
                    was_unreadable: false,
                });
                self.history
                    .worker
                    .enqueue(history::HistoryJob::LoadOrRetrySave {
                        op_gen,
                        dir,
                        pending_save: None,
                    });
            }
        }
    }

    /// *Forget history*: deletes the file; history is off afterwards.
    fn forget_history(&mut self) {
        let Some(dir) = self.history.dir.clone() else {
            return;
        };
        self.history.forget_pending = true;
        self.history.changes.clear();
        self.history.kept_keys.clear();
        self.history.recorded_once = false;
        self.history.skipped.clear();
        self.history.open = false;
        self.history.op_gen += 1;
        let op_gen = self.history.op_gen;
        self.history.pending = Some(PendingOp::Forget);
        self.history
            .worker
            .enqueue(history::HistoryJob::Forget { op_gen, dir });
    }

    /// An older save of a "Turn on" that a newer save merged into already
    /// created history.txt. History is on from here, even if the newer save
    /// fails, so the screen matches the disk.
    fn apply_stale_history_result(&mut self, res: history::HistoryResult) {
        if let (
            history::HistoryResult::Saved {
                saved: Some(on_disk),
                ..
            },
            Some(PendingOp::Save(p) | PendingOp::RetryOn(p)),
        ) = (res, self.history.pending.as_mut())
        {
            if p.from_off {
                p.from_off = false;
                if p.kind == SaveKind::TurnOn {
                    p.kind = SaveKind::Scan;
                }
                self.history.state = history::Loaded::On(on_disk);
            }
        }
    }

    /// Drains completed results from the background history worker, ignoring
    /// any superseded generations.
    fn poll_history(&mut self) {
        while let Some(res) = self.history.worker.try_recv() {
            if res.op_gen() != self.history.op_gen {
                self.apply_stale_history_result(res);
                continue;
            }
            let Some(pending) = self.history.pending.take() else {
                continue;
            };
            match (pending, res) {
                (
                    PendingOp::Save(p) | PendingOp::RetryOn(p),
                    history::HistoryResult::Saved { result, .. },
                ) => match result {
                    Ok(()) => {
                        self.history.state = history::Loaded::On(p.snapshot);
                        for key in p.keys {
                            self.history.kept_keys.insert(key);
                        }
                        if !p.changes.is_empty() {
                            for ch in p.changes {
                                self.history
                                    .changes
                                    .retain(|existing| existing.key != ch.key);
                                self.history.changes.push(ch);
                            }
                            self.history
                                .changes
                                .sort_by(|a, b| b.grew().cmp(&a.grew()).then(b.now.cmp(&a.now)));
                        }
                        self.history.save_error = None;
                        if let Some(note) = p.note_on_ok {
                            self.history.note = Some(note);
                        }
                    }
                    Err(e) => {
                        if p.from_off {
                            self.history.state = history::Loaded::Off;
                            self.history.recorded_once = false;
                            self.history.skipped.clear();
                            self.history.save_error = Some(format!(
                                "Mopper couldn't turn history on: {e}. History stays off."
                            ));
                        } else {
                            if !p.cleaned.is_empty() {
                                if let history::Loaded::On(h) = &mut self.history.state {
                                    for (at, c) in p.cleaned {
                                        h.record_cleaned(at, self.cal, c);
                                    }
                                }
                            }
                            let msg = match p.kind {
                                SaveKind::Cleaned => format!(
                                    "Mopper couldn't save this cleaning to its history: {e}."
                                ),
                                SaveKind::TurnOn => format!(
                                    "Mopper couldn't turn history on: {e}. History stays off."
                                ),
                                SaveKind::Scan | SaveKind::Retry => {
                                    format!("Mopper couldn't save this scan to its history: {e}.")
                                }
                            };
                            self.history.save_error = Some(msg);
                        }
                    }
                },
                (PendingOp::RetryOn(_), history::HistoryResult::RetryUnreadable { why, .. }) => {
                    self.history.state = history::Loaded::Unreadable(why);
                    self.history.save_error = None;
                }
                (
                    PendingOp::Load { was_unreadable },
                    history::HistoryResult::Loaded { loaded, .. },
                ) => {
                    if was_unreadable {
                        self.history.state = loaded;
                        self.history.save_error = None;
                        self.history.note = None;
                        self.history.changes.clear();
                        self.history.kept_keys.clear();
                        self.history.recorded_once = false;
                        self.history.skipped.clear();
                        if matches!(self.history.state, history::Loaded::On(_)) {
                            self.remember();
                        }
                    } else {
                        match loaded {
                            history::Loaded::On(h) => {
                                self.history.state = history::Loaded::On(h);
                                self.history.save_error = None;
                                self.history.note = None;
                                self.remember();
                            }
                            history::Loaded::Unreadable(why) => {
                                self.history.state = history::Loaded::Unreadable(why);
                                self.history.save_error = None;
                            }
                            history::Loaded::Off => {
                                if self.history.save_error.is_some() {
                                    self.turn_history_on();
                                }
                            }
                        }
                    }
                }
                (PendingOp::Forget, history::HistoryResult::Forgotten { result, .. }) => {
                    self.history.forget_pending = result.is_err();
                    match result {
                        Ok(()) => {
                            self.history.state = history::Loaded::Off;
                            self.history.save_error = None;
                            self.history.note = Some(
                                "History forgotten: Mopper deleted its history file, and history is off."
                                    .into(),
                            );
                        }
                        Err((e, reloaded)) => {
                            self.history.state = reloaded;
                            self.history.save_error =
                                Some(format!("Mopper couldn't delete its history file: {e}."));
                            self.history.note = None;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    #[cfg(test)]
    fn flush_history(&mut self) {
        self.history.worker.flush();
        self.poll_history();
        while self.history.pending.is_some() {
            self.history.worker.flush();
            self.poll_history();
        }
    }

    // --------------------------------------------------------- uninstall --

    /// Whether the cleaner is currently recycling rows belonging to `Stage::Found`.
    fn cleaning_leftovers(&self) -> bool {
        let Some(UninstallJob {
            stage: Stage::Found { rows, .. },
            ..
        }) = &self.uninstall
        else {
            return false;
        };
        matches!(
            &self.clean_state,
            CleanState::Running { logs, .. } if logs.iter().any(|(i, _)| rows.contains(i))
        )
    }

    /// An uninstall is under way: starting, waiting, looking, or recycling leftovers.
    fn uninstall_busy(&self) -> bool {
        matches!(
            self.uninstall.as_ref().map(|j| &j.stage),
            Some(Stage::Starting(_) | Stage::Waiting { .. } | Stage::Looking(_))
        ) || self.cleaning_leftovers()
    }

    /// Measured size of an app's own install folder from its cached drive tree.
    fn app_size_for(&self, own: Option<&Path>, drive_idx: Option<usize>) -> Option<(u64, bool)> {
        let own = own?;
        let d = drive_idx
            .and_then(|idx| self.drives.get(idx))
            .filter(|d| d.scanned())?;
        let rel = platform::rel_comps(own, &d.info.root);
        // Under 1 MB a folder is folded into its parent: no size of its own.
        node_at(&d.tree, &rel)
            .filter(|_| !rel.is_empty())
            .map(|n| (n.bytes, n.unreadable > 0))
    }

    /// Whether the drive holding `row`'s own install folder is still queued or
    /// scanning, so its size can arrive once that drive finishes.
    fn app_drive_pending(&self, row: &AppRow) -> bool {
        row.drive_idx
            .and_then(|idx| self.drives.get(idx))
            .is_some_and(|d| matches!(d.status, DriveStatus::Queued | DriveStatus::Scanning(_)))
    }

    /// Sorts `apps_view` largest-first (measured desc, then name asc).
    fn sort_apps_view_largest(&mut self) {
        self.apps_view.sort_by(|a, b| {
            b.size
                .map(|s| s.0)
                .cmp(&a.size.map(|s| s.0))
                .then_with(|| a.name_lower.cmp(&b.name_lower))
        });
        self.apps_view_rev = self.apps_view_rev.wrapping_add(1);
        self.visible_apps_cache = None;
    }

    /// Recomputes measured sizes for open *Installed apps* rows in place
    /// without changing row order (decision 12).
    fn backfill_app_sizes(&mut self) {
        if !self.apps_open {
            return;
        }
        let mut updated = false;
        for i in 0..self.apps_view.len() {
            if self.apps_view[i].gone {
                continue;
            }
            let new_size = self.app_size_for(
                self.apps_view[i].own_folder.as_deref(),
                self.apps_view[i].drive_idx,
            );
            if new_size.is_some() && self.apps_view[i].size != new_size {
                self.apps_view[i].size = new_size;
                updated = true;
            }
        }
        if updated {
            self.apps_sizes_updated = true;
        }
    }

    /// *Installed apps*: what Settings › Apps lists with a way to uninstall
    /// it, with its install folder's measured size, largest first.
    fn app_rows(&self) -> Vec<AppRow> {
        let mut rows: Vec<AppRow> = self
            .apps
            .iter()
            .filter(|a| a.removable && a.source != AppSource::Shortcut)
            .map(|a| {
                let mut row = AppRow::new(a.clone(), None, &self.dirs, &self.drives);
                row.size = self.app_size_for(row.own_folder.as_deref(), row.drive_idx);
                row
            })
            .collect();
        rows.sort_by(|a, b| {
            b.size
                .map(|s| s.0)
                .cmp(&a.size.map(|s| s.0))
                .then_with(|| a.name_lower.cmp(&b.name_lower))
        });
        rows
    }

    fn ask_uninstall(&mut self, row: usize) {
        if self.uninstall_busy() || matches!(self.clean_state, CleanState::Running { .. }) {
            return;
        }
        let Some(r) = self.apps_view.get(row).filter(|r| !r.gone) else {
            return;
        };
        if r.app.source == AppSource::Store {
            // Store apps are uninstalled in Settings (decision 18 lets Mopper open it).
            platform::open_tool(WinTool::InstalledApps);
            return;
        }
        self.uninstall = Some(UninstallJob {
            app: r.app.clone(),
            stage: Stage::Ask,
        });
        self.visible_apps_cache = None;
    }

    /// *Uninstall {app}* confirmed: starts its own uninstaller.
    fn go_uninstall(&mut self) {
        if matches!(self.clean_state, CleanState::Running { .. }) {
            return;
        }
        let Some(job) = self
            .uninstall
            .as_mut()
            .filter(|j| matches!(j.stage, Stage::Ask))
        else {
            return;
        };
        let (app, start, ctx) = (job.app.clone(), self.os.start, crate::UI_CTX.get().cloned());
        job.stage = match std::thread::Builder::new()
            .name("mopper-uninstall".into())
            .spawn(move || {
                let r = start(&app);
                if let Some(c) = ctx {
                    c.request_repaint();
                }
                r
            }) {
            Ok(h) => Stage::Starting(h),
            Err(e) => Stage::Note {
                text: format!(
                    "Mopper couldn't start the uninstaller for {} ({e}). Nothing changed.",
                    job.app.name
                ),
                action: Some(RecoveryAction::Tool(WinTool::InstalledApps)),
            },
        };
    }

    /// Moves the uninstall along. Returns how soon to look again.
    fn poll_uninstall(&mut self) -> Option<Duration> {
        let mut job = self.uninstall.take()?;
        let name = job.app.name.clone();
        let mut again = None;
        job.stage = match job.stage {
            Stage::Starting(h) if h.is_finished() => match h.join() {
                Ok(Ok(process)) => {
                    let now = Instant::now();
                    again = Some(Duration::from_millis(1000));
                    Stage::Waiting { checked: now, gone: None, process, started: now, exited: None }
                }
                Ok(Err(platform::NotStarted::Declined)) => Stage::Note {
                    text: format!("You said no to Windows' prompt, so {name} wasn't uninstalled. Nothing changed."),
                    action: None,
                },
                Ok(Err(platform::NotStarted::Failed(why))) => Stage::Note {
                    text: format!("Windows didn't start the uninstaller for {name}: {why}. Nothing changed."),
                    action: Some(RecoveryAction::Tool(WinTool::InstalledApps)),
                },
                Err(_) => Stage::Note {
                    text: format!("Mopper couldn't tell whether the uninstaller for {name} started. If it did, Scan again finds what it left once it's done."),
                    action: Some(RecoveryAction::ScanAgain),
                },
            },
            Stage::Waiting { checked, gone, process, started, exited } if checked.elapsed() >= Duration::from_secs(1) => {
                // Gone for good, not for a moment: an installer that rolls
                // back lists the app again, and an uninstaller removes its
                // entry near its end, while it may still be removing files.
                // Likewise, if the started process closes while Windows still
                // lists the app for SETTLE, exit the blocking wait so Mopper
                // stays responsive and lets the user *Check again*.
                let now = Instant::now();
                let exited = exited.or_else(|| process.as_ref().is_some_and(platform::UninstallProcess::has_exited).then_some(now));
                match (self.os.listed)(&job.app) {
                    true if exited.is_some_and(|e| e.elapsed() >= SETTLE) => Stage::StillListed { checked_again: false },
                    true => {
                        again = Some(Duration::from_secs(1));
                        Stage::Waiting { checked: now, gone: None, process, started, exited }
                    }
                    false if gone.is_some_and(|g| g.elapsed() >= SETTLE) => {
                        again = Some(Duration::from_millis(250));
                        self.start_looking(&job.app)
                    }
                    false => {
                        again = Some(Duration::from_secs(1));
                        Stage::Waiting { checked: now, gone: gone.or(Some(now)), process, started, exited }
                    }
                }
            }
            Stage::Looking(h) if h.is_finished() => match h.join() {
                Ok(left) => self.found(&job.app, left),
                Err(_) => Stage::Note {
                    text: format!("Windows no longer lists {name}, but Mopper stopped while looking for what it left. Scan again looks again."),
                    action: Some(RecoveryAction::ScanAgain),
                },
            },
            stage => {
                again = match stage {
                    Stage::Starting(_) | Stage::Looking(_) => Some(Duration::from_millis(250)),
                    Stage::Waiting { .. } => Some(Duration::from_secs(1)),
                    _ => None,
                };
                stage
            }
        };
        self.uninstall = Some(job);
        again
    }

    /// *Check again* after an uninstaller closed while Windows still listed
    /// the app (e.g. a stub uninstaller that handed off to another window).
    fn check_uninstall_again(&mut self) {
        let Some(mut job) = self.uninstall.take() else {
            return;
        };
        if matches!(job.stage, Stage::StillListed { .. }) {
            job.stage = if (self.os.listed)(&job.app) {
                Stage::StillListed {
                    checked_again: true,
                }
            } else {
                // A stub can exit while its child is still installing or rolling back.
                let now = Instant::now();
                Stage::Waiting {
                    checked: now,
                    gone: Some(now),
                    process: None,
                    started: now,
                    exited: None,
                }
            };
        }
        self.uninstall = Some(job);
    }

    /// Windows no longer lists the app: look for what it left, off the
    /// window's thread, only in folders on drives Mopper may read
    /// (decision 7).
    fn start_looking(&self, app: &InstalledApp) -> Stage {
        let roots: Vec<PathBuf> = self
            .drives
            .iter()
            .filter(|d| d.info.kind == DriveKind::Internal || d.scanned())
            .map(|d| d.info.root.clone())
            .collect();
        let dirs = if roots.is_empty() {
            self.dirs.clone()
        } else {
            self.dirs.only_on(&roots)
        };
        // Caches with a row of their own stay with that row, as in a scan;
        // what is in them now is what cleaning the leftover leaves.
        let listed: Vec<(PathBuf, Option<u64>)> = self
            .findings
            .iter()
            .filter(|f| f.group == Group::CachesTemp)
            .flat_map(|f| f.paths.iter().map(|p| (p.clone(), None)))
            .collect();
        let (app, apps_now, cancel, ctx) = (
            app.clone(),
            self.os.apps,
            self.scan.shutdown.clone(),
            crate::UI_CTX.get().cloned(),
        );
        let name = app.name.clone();
        match std::thread::Builder::new().name("mopper-left".into()).spawn(move || {
            let now = apps_now(&dirs);
            let left = uninstall::left_behind(&app, now, &dirs, &listed, &cancel);
            if let Some(c) = ctx {
                c.request_repaint();
            }
            left
        }) {
            Ok(h) => Stage::Looking(h),
            Err(e) => Stage::Note {
                text: format!("Windows no longer lists {name}. Mopper couldn't look for what it left ({e}); Scan again looks again."),
                action: Some(RecoveryAction::ScanAgain),
            },
        }
    }

    /// What the app left goes under App leftovers (unticked, decision 9),
    /// and the window asks about it under the app's row.
    fn found(&mut self, app: &InstalledApp, left: uninstall::Left) -> Stage {
        let mut rows = Vec::new();
        for f in left.findings {
            if let Some(i) = self
                .findings
                .iter()
                .position(|g| g.group == Group::Leftovers && g.paths == f.paths)
            {
                // Already listed by the scan: the fresh measurement, and the
                // words of what left it, take its place unless it was cleaned.
                if self.outcome[i].is_none() {
                    let drive = self.drive_of(&f);
                    self.findings[i] = f;
                    if let Some(slot) = self.finding_drive.get_mut(i) {
                        *slot = drive;
                    }
                    self.include_personal.retain(|(j, _)| *j != i);
                }
                rows.push(i);
                continue;
            }
            let drive = self.drive_of(&f);
            if self.finding_drive.len() < self.findings.len() {
                self.finding_drive = self.findings.iter().map(|g| self.drive_of(g)).collect();
            }
            rows.push(self.findings.len());
            self.checked.push(false);
            self.outcome.push(None);
            self.finding_drive.push(drive);
            self.order[Group::Leftovers as usize].push(self.findings.len());
            self.findings.push(f);
        }
        self.apps = left.apps;
        self.apps_loaded = true;
        self.folder_explanations.clear();
        self.folder_explanations_apps_loaded = true;
        if let Some(insp) = self.inspected.as_mut() {
            insp.cache = None;
        }
        for r in self.apps_view.iter_mut().filter(|r| r.app == *app) {
            r.gone = true;
        }
        Stage::Found {
            rows,
            shared: left.shared,
            elsewhere: left.elsewhere,
            stopped: false,
        }
    }

    /// *Recycle* under the uninstalled app: cleans exactly what it left, as
    /// the dock would, without touching what else is ticked.
    fn clean_left(&mut self) {
        let Some(UninstallJob {
            stage: Stage::Found { rows, .. },
            ..
        }) = &self.uninstall
        else {
            return;
        };
        let rows: Vec<usize> = rows
            .iter()
            .copied()
            .filter(|&i| self.outcome[i].is_none() && self.findings[i].cleanable())
            .collect();
        if rows.is_empty() || self.clean_blocker().is_some() {
            return;
        }
        if matches!(self.clean_state, CleanState::Confirm) {
            self.clean_state = CleanState::Idle;
        }
        if matches!(self.clean_state, CleanState::Idle) {
            if let Some(UninstallJob {
                stage: Stage::Found { stopped, .. },
                ..
            }) = self.uninstall.as_mut()
            {
                *stopped = false;
            }
            self.last_clean = None;
            self.start_cleaning_these(rows);
        }
    }

    /// *What grew* on the selected drive: growth worth a line of its own.
    fn grew_rows(&self) -> Vec<&history::Change> {
        self.history
            .changes
            .iter()
            .filter(|c| c.drive == self.drive_sel && c.grew() >= history::WORTH_SAYING)
            .collect()
    }

    /// The history line in an opened row's evidence.
    fn history_line(&self, i: usize) -> Option<String> {
        let (key, _) = history::key_of(&self.findings[i])?;
        let ch = self.history.changes.iter().find(|c| c.key == key)?;
        let date = history::date_text(ch.since, (self.clock)(), self.cal);
        Some(match ch.cleaned_from {
            Some(before) => format!(
                "Mopper cleaned this on {date}, from {} down to {}. This scan measured {}.",
                amount(before),
                amount(ch.then),
                amount(ch.now)
            ),
            None if ch.now > ch.then => format!(
                "On {date} this was {}: it grew {} since.",
                amount(ch.then),
                amount(ch.now - ch.then)
            ),
            None if ch.now < ch.then => format!(
                "On {date} this was {}: it's {} smaller now.",
                amount(ch.then),
                amount(ch.then - ch.now)
            ),
            None => format!("On {date} this was the same size."),
        })
    }

    fn managed(&self) -> Vec<Managed> {
        let Some(d) = self.drives.get(self.drive_sel) else {
            return vec![];
        };
        let root_file = |n: &str| {
            d.root_files
                .iter()
                .find(|f| f.0.eq_ignore_ascii_case(n))
                .map(|f| f.1)
        };
        let mut v = Vec::new();
        if let Some(old) = d.tree.child("Windows.old") {
            v.push(Managed {
                name: "Previous Windows",
                consequence: "Removing it gives up going back to the last Windows version.",
                bytes: Some(old.bytes),
                action: ManagedAction::Tool(WinTool::StorageSettings),
            });
        }
        if d.info.recycle_bin > 0 {
            v.push(Managed {
                name: "Recycle Bin",
                consequence: "Files you deleted. Emptying it makes them unrecoverable.",
                bytes: Some(d.info.recycle_bin),
                action: ManagedAction::Tool(WinTool::RecycleBin),
            });
        }
        if let Some(b) = root_file("hiberfil.sys") {
            v.push(Managed {
                name: "Hibernation file",
                consequence: "Turning hibernation off removes it. Hibernate and Fast Startup stop working.",
                bytes: Some(b),
                action: ManagedAction::Directions {
                    text: "Open Terminal as administrator and run: powercfg /h off. Run powercfg /h on to undo.",
                    command: "powercfg /h off",
                },
            });
        }
        if let Some(b) = root_file("pagefile.sys") {
            v.push(Managed {
                name: "Page file",
                consequence: "Windows uses it as extra memory. Making it smaller can make apps fail when memory runs out.",
                bytes: Some(b),
                action: ManagedAction::Tool(WinTool::PerformanceOptions),
            });
        }
        if !v.is_empty() {
            v.push(Managed {
                name: "Restore points",
                consequence: "Older points let you undo bad updates and installs. Mopper can't measure them without admin rights.",
                bytes: None,
                action: ManagedAction::Tool(WinTool::SystemProtection),
            });
        }
        v
    }
}

impl eframe::App for MopperApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.history.worker.shutdown();
    }
}

impl MopperApp {
    /// One frame of the window. Separate from `ui` so tests can draw it
    /// without eframe.
    fn draw(&mut self, ui: &mut Ui) {
        if ui.ctx().input(|i| {
            i.events
                .iter()
                .any(|e| matches!(e, egui::Event::WindowFocused(true)))
        }) {
            self.reduced_motion = platform::reduced_motion();
            self.motion().apply_to_ctx(ui.ctx());
        }
        update_keyboard_focus_mode(ui.ctx());
        self.drain_events();
        self.poll_history();
        if let CleanState::Running { handle, .. } = &self.clean_state {
            if handle.as_ref().is_some_and(|h| h.is_finished()) {
                self.finish_cleaning();
            } else {
                // Often enough for the progress line; the thread also wakes
                // the window when it ends.
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
        }
        if self.retry.is_some() {
            self.drain_retry();
            if self
                .retry
                .as_ref()
                .is_some_and(|r| r.handle.as_ref().is_some_and(|h| h.is_finished()))
            {
                self.finish_retry();
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(250));
            }
        }
        let mut focus_after: Option<egui::Id> = None;
        let close_requested = ui.ctx().input(|i| i.viewport().close_requested());
        match self.close_guard {
            CloseGuard::ReadyToClose => {}
            CloseGuard::Draining { started } => {
                if !self.has_guarded_work() {
                    self.close_guard = CloseGuard::ReadyToClose;
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                } else {
                    if close_requested {
                        ui.ctx()
                            .send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    }
                    let elapsed = started.elapsed();
                    if elapsed < CLOSE_DRAIN_GRACE {
                        ui.ctx().request_repaint_after(
                            CLOSE_DRAIN_GRACE
                                .saturating_sub(elapsed)
                                .min(Duration::from_millis(250)),
                        );
                    }
                }
            }
            CloseGuard::Prompt => {
                if !self.has_guarded_work() {
                    self.close_guard = CloseGuard::Idle;
                } else if close_requested {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::CancelClose);
                }
            }
            CloseGuard::Idle => {
                if close_requested && self.has_guarded_work() {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.close_guard = CloseGuard::Prompt;
                    focus_after = Some(close_guard_keep_id());
                    ui.ctx().request_repaint();
                }
            }
        }
        if let Some(after) = self.poll_uninstall() {
            ui.ctx().request_repaint_after(after);
        }
        if let Some(after) = self.poll_inspect() {
            ui.ctx().request_repaint_after(after);
        }
        if let Some((_, at)) = &self.copied {
            let elapsed = at.elapsed();
            if elapsed >= COPIED_FOR {
                self.copied = None;
            } else {
                ui.ctx()
                    .request_repaint_after(COPIED_FOR.saturating_sub(elapsed));
            }
        }
        // Repaint only while a drive is being walked (for the file counter);
        // otherwise only scan events and input wake the window.
        if self.scan.progress.drive.load(Relaxed) != usize::MAX {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        let (sweep_alpha, _) = self.active_sweep(ui.ctx());
        if sweep_alpha > 0.001 && self.sweep_animated(ui.ctx()) {
            ui.ctx().request_repaint_after(motion::SWEEP_FRAME_INTERVAL);
        }
        if self.drive_sel >= self.drives.len() {
            self.drive_sel = 0;
        }
        self.sync_folder_explanations();
        self.sync_visible_apps();
        self.sync_inspected_cache();
        let sel = self.selection();
        let mut c = Clicks::default();
        let modal_open = matches!(
            self.close_guard,
            CloseGuard::Prompt | CloseGuard::Draining { .. }
        );

        // Global keyboard shortcuts (Escape cancellation and F5 / Ctrl+R scan).
        if !modal_open
            && self.can_scan_again()
            && ui.input_mut(|i| {
                i.consume_key(egui::Modifiers::NONE, egui::Key::F5)
                    || i.consume_key(egui::Modifiers::COMMAND, egui::Key::R)
            })
        {
            c.scan_again = true;
            ui.ctx().request_repaint();
        }
        let (hovering_files, dropped_path) = if modal_open {
            (false, None)
        } else {
            ui.ctx().input(|i| {
                let hovering = !i.raw.hovered_files.is_empty();
                let dropped = i.raw.dropped_files.first().map(|f| f.path().to_path_buf());
                (hovering, dropped)
            })
        };
        if let Some(path) = dropped_path {
            c.inspect = Some(path);
        }

        egui::Panel::top("header")
            .resizable(false)
            .exact_size(48.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(ABYSS)
                    .inner_margin(Margin::symmetric(16, 0))
                    .stroke(Stroke::new(1.0, SHORE)),
            )
            .show(ui, |ui| self.header(ui, &mut c));
        // Draw the main area before the dock so Tab/Shift+Tab and AccessKit
        // traverse Header -> Left column -> Checklist -> Dock in visual reading order.
        egui::CentralPanel::default()
            .frame(Frame::NONE)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let full = ui.available_rect_before_wrap();
                let dock_h = 68.0f32.min(full.height());
                let main_h = (full.height() - dock_h).max(0.0);
                let main_rect = Rect::from_min_size(full.min, Vec2::new(full.width(), main_h));
                let dock_rect = Rect::from_min_size(
                    Pos2::new(full.min.x, full.min.y + main_h),
                    Vec2::new(full.width(), dock_h),
                );

                ui.scope_builder(egui::UiBuilder::new().max_rect(main_rect), |ui| {
                    ui.shrink_clip_rect(main_rect);
                    Frame::new()
                        .fill(ABYSS)
                        .inner_margin(Margin {
                            left: 16,
                            right: 6,
                            top: 12,
                            bottom: 12,
                        })
                        .show(ui, |ui| {
                            ui.set_min_size(ui.available_size());
                            if ui.available_width() >= 1100.0 - 22.0 {
                                let h = ui.available_height();
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = 18.0;
                                    let down = egui::Layout::top_down(egui::Align::Min);
                                    ui.allocate_ui_with_layout(Vec2::new(300.0, h), down, |ui| {
                                        ui.set_width(300.0);
                                        egui::ScrollArea::vertical()
                                            .id_salt("left")
                                            .auto_shrink([false, false])
                                            .show(ui, |ui| {
                                                self.left_column_with(ui, &mut c, sel);
                                            });
                                    });
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(ui.available_width(), h),
                                        down,
                                        |ui| self.checklist(ui, &mut c, false),
                                    );
                                });
                            } else {
                                self.narrow_strip_with(ui, &mut c, sel);
                                self.checklist(ui, &mut c, true);
                            }
                        });
                });

                ui.scope_builder(egui::UiBuilder::new().max_rect(dock_rect), |ui| {
                    ui.shrink_clip_rect(dock_rect);
                    Frame::new()
                        .fill(DEEP)
                        .inner_margin(Margin::symmetric(16, 0))
                        .stroke(Stroke::new(1.0, SHORE))
                        .show(ui, |ui| {
                            ui.set_min_size(ui.available_size());
                            self.dock_with(ui, &mut c, sel);
                        });
                });
            });
        if modal_open {
            self.close_guard_overlay(ui.ctx(), &mut c);
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                if matches!(self.close_guard, CloseGuard::Prompt) {
                    c.close_guard = Some(CloseGuardClick::KeepRunning);
                }
                ui.ctx().request_repaint();
            }
        } else if hovering_files {
            drop_overlay(ui.ctx());
        }
        // Let visible tooltips consume Escape before dismissing the underlying panel.
        let can_escape = !modal_open
            && (matches!(self.clean_state, CleanState::Confirm)
                || (self.uninstall.is_some() && !self.uninstall_busy())
                || self.open_row.is_some()
                || self.directions.is_some()
                || !self.open_folder.is_empty()
                || self.inspected.is_some());
        if can_escape && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            if matches!(self.clean_state, CleanState::Confirm) {
                c.clean = Some(CleanClick::Cancel);
                focus_after = Some(dock_clean_id());
            } else if self.uninstall.is_some() && !self.uninstall_busy() {
                if let Some(job) = self
                    .uninstall
                    .as_ref()
                    .filter(|j| matches!(j.stage, Stage::Ask))
                {
                    if let Some(k) = self.apps_view.iter().position(|r| r.app == job.app) {
                        focus_after = Some(uninstall_link_id(k));
                    }
                }
                c.uninstall_close = true;
            } else if self.open_row.is_some() {
                self.open_row = None;
                self.open_kept = false;
            } else if self.directions.is_some() {
                c.dismiss_directions = true;
            } else if !self.open_folder.is_empty() {
                self.open_folder.clear();
            } else if self.inspected.is_some() {
                c.inspect_close = true;
            }
            ui.ctx().request_repaint();
        }
        // Consume any one-shot scroll target drawn this frame before applying new clicks.
        self.scroll_to_row = None;
        // Restoring focus when Cancel buttons dismiss confirmation panels.
        if focus_after.is_none() {
            if matches!(c.clean, Some(CleanClick::Cancel))
                && matches!(self.clean_state, CleanState::Confirm)
            {
                focus_after = Some(dock_clean_id());
            } else if c.uninstall_close {
                if let Some(job) = self
                    .uninstall
                    .as_ref()
                    .filter(|j| matches!(j.stage, Stage::Ask))
                {
                    if let Some(k) = self.apps_view.iter().position(|r| r.app == job.app) {
                        focus_after = Some(uninstall_link_id(k));
                    }
                }
            }
        }
        self.apply_with_ctx(c, Some(ui.ctx()));
        if let Some(id) = focus_after {
            ui.ctx().memory_mut(|m| m.request_focus(id));
            ui.ctx().request_repaint();
        }
    }
}

impl MopperApp {
    fn has_guarded_work(&self) -> bool {
        matches!(self.clean_state, CleanState::Running { .. }) || self.retry.is_some()
    }

    fn force_close_anyway(&mut self, ctx: Option<&egui::Context>) {
        if matches!(self.clean_state, CleanState::Running { .. }) {
            let mut prev = std::mem::replace(&mut self.clean_state, CleanState::Idle);
            if let CleanState::Running { logs, cancel, .. } = &mut prev {
                cancel.store(true, Relaxed);
                let logs = std::mem::take(logs);
                self.after_stop(&logs);
            }
        }
        if self.retry.is_some() {
            self.drain_retry();
            if let Some(mut state) = self.retry.take() {
                state.cancel.cancel();
                if state.done > 0 {
                    let jobs = std::mem::take(&mut state.jobs);
                    let results = std::mem::take(&mut state.results);
                    self.retry_note = Some(self.apply_retry_partial(
                        &jobs,
                        &results,
                        "Cancelled measuring as administrator",
                    ));
                    self.remember();
                }
            }
        }
        self.close_guard = CloseGuard::ReadyToClose;
        if let Some(ctx) = ctx {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ctx.request_repaint();
        }
    }

    fn close_guard_overlay(&self, ctx: &egui::Context, c: &mut Clicks) {
        let screen = ctx.content_rect();
        let cleaning = matches!(self.clean_state, CleanState::Running { .. });
        let history_on = matches!(self.history.state, history::Loaded::On(_));
        let (deleted, recycled) = self.progress();
        let retry_counts = self.retry.as_ref().map(|r| {
            let total = if r.jobs.is_empty() {
                r.results.len()
            } else {
                r.jobs.len()
            };
            (r.done, total)
        });
        let keep_label = if cleaning {
            "Keep running"
        } else {
            "Keep measuring"
        };
        let esc_hint = if cleaning {
            "Press Esc to keep running."
        } else {
            "Press Esc to keep measuring."
        };
        let clean_progress = match (deleted, recycled) {
            (d, r) if d > 0 && r > 0 => {
                format!("Deleted {} and recycled {} so far.", amount(d), amount(r))
            }
            (d, 0) if d > 0 => format!("Deleted {} so far.", amount(d)),
            (0, r) if r > 0 => format!("Recycled {} so far.", amount(r)),
            _ => "Starting cleanup.".to_string(),
        };
        let retry_progress = retry_counts.map(|(done, total)| {
            format!(
                "Measured {done} of {total} {} so far.",
                if total == 1 { "folder" } else { "folders" }
            )
        });

        egui::Area::new(egui::Id::unique("close-guard-overlay"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                ui.set_min_size(screen.size());
                let (bg_rect, _) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(
                    bg_rect,
                    0.0,
                    Color32::from_rgba_unmultiplied(ABYSS.r(), ABYSS.g(), ABYSS.b(), 210),
                );
                let card_w = 460.0f32.min((screen.width() - 32.0).max(260.0));
                let card_max_h = (screen.height() - 32.0).max(160.0);
                let card_bounds = Rect::from_center_size(
                    screen.center(),
                    Vec2::new(card_w, card_max_h),
                );
                ui.scope_builder(
                    UiBuilder::new()
                        .max_rect(card_bounds)
                        .layout(egui::Layout::centered_and_justified(
                            egui::Direction::TopDown,
                        )),
                    |ui| {
                        Frame::new()
                            .fill(DEEP)
                            .corner_radius(10.0)
                            .stroke(Stroke::new(2.0, CAUTION))
                            .inner_margin(Margin::same(24))
                            .shadow(egui::Shadow {
                                offset: [0, 8],
                                blur: 24,
                                spread: 0,
                                color: Color32::from_black_alpha(115),
                            })
                            .show(ui, |ui| {
                                ui.set_width(card_w - 48.0);
                                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(0.0, 8.0);
                                    match self.close_guard {
                                        CloseGuard::Prompt => {
                                            let title = if cleaning {
                                                "Cleaning is still running"
                                            } else {
                                                "Measuring as administrator is still running"
                                            };
                                            let body = if cleaning {
                                                format!(
                                                    "{clean_progress} Stopping finishes the current file{} before Mopper closes.",
 if history_on { " and saves your cleanup history" } else { "" }
                                                )
                                            } else {
                                                let prog = retry_progress
                                                    .as_deref()
                                                    .unwrap_or("Measuring protected folders.");
                                                format!(
                                                    "{prog} Stopping ends the measurement{} before Mopper closes.",
 if history_on { " and saves completed folder measurements to your history" } else { "" }
                                                )
                                            };
                                            let title_resp = ui.label(
                                                RichText::new(title)
                                                    .size(18.0)
                                                    .family(semi())
                                                    .color(FOAM),
                                            );
                                            a11y::live_status(&title_resp, title);
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(body).size(13.0).color(MIST),
                                                )
                                                .wrap(),
                                            );
                                            ui.add_space(2.0);
                                            ui.label(
                                                RichText::new(esc_hint).size(12.0).color(MIST),
                                            );
                                            ui.add_space(12.0);

                                            let stop_label = "Stop and close";
                                            let stop_w = ui
                                                .painter()
                                                .layout_no_wrap(
                                                    stop_label.into(),
                                                    FontId::proportional(15.0),
                                                    Color32::PLACEHOLDER,
                                                )
                                                .size()
                                                .x
                                                + 36.0;
                                            let keep_w = ui
                                                .painter()
                                                .layout_no_wrap(
                                                    keep_label.into(),
                                                    FontId::new(15.0, semi()),
                                                    Color32::PLACEHOLDER,
                                                )
                                                .size()
                                                .x
                                                + 36.0;
                                            let gap = 12.0;
                                            let avail_w = ui.available_width();
                                            let (row_rect, _) = ui.allocate_exact_size(
                                                Vec2::new(avail_w, 40.0),
                                                Sense::hover(),
                                            );
                                            let keep_rect = Rect::from_min_size(
                                                Pos2::new(
                                                    (row_rect.max.x - keep_w).max(row_rect.min.x),
                                                    row_rect.min.y,
                                                ),
                                                Vec2::new(keep_w.min(avail_w), 40.0),
                                            );
                                            let stop_rect = Rect::from_min_size(
                                                Pos2::new(
                                                    (keep_rect.min.x - gap - stop_w)
                                                        .max(row_rect.min.x),
                                                    row_rect.min.y,
                                                ),
                                                Vec2::new(
                                                    stop_w
                                                        .min((keep_rect.min.x - gap - row_rect.min.x).max(0.0)),
                                                    40.0,
                                                ),
                                            );
                                            let stop_resp = button_in_rect(
                                                ui,
                                                stop_rect,
                                                close_guard_stop_id(),
                                                stop_label,
                                                false,
                                                true,
                                                None,
                                            );
                                            if stop_resp.clicked() {
                                                c.close_guard = Some(CloseGuardClick::StopAndClose);
                                            }
                                            let keep_resp = button_in_rect(
                                                ui,
                                                keep_rect,
                                                close_guard_keep_id(),
                                                keep_label,
                                                true,
                                                true,
                                                None,
                                            );
                                            if keep_resp.clicked() {
                                                c.close_guard = Some(CloseGuardClick::KeepRunning);
                                            }
                                        }
                                        CloseGuard::Draining { started } => {
                                            let title = if cleaning {
                                                "Stopping cleanup…"
                                            } else {
                                                "Stopping measurement…"
                                            };
                                            let body = if cleaning {
                                                format!(
                                                    "{clean_progress} Finishing the current file{} before Mopper closes.",
 if history_on { " and saving cleanup history" } else { "" }
                                                )
                                            } else {
                                                let prog = retry_progress
                                                    .as_deref()
                                                    .unwrap_or("Stopping elevated measurement.");
                                                format!(
                                                    "{prog} Finishing the current folder{} before Mopper closes.",
 if history_on { " and saving completed measurements to your history" } else { "" }
                                                )
                                            };
                                            let title_resp = ui.label(
                                                RichText::new(title)
                                                    .size(18.0)
                                                    .family(semi())
                                                    .color(FOAM),
                                            );
                                            a11y::live_status(&title_resp, title);
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(body).size(13.0).color(MIST),
                                                )
                                                .wrap(),
                                            );
                                            if started.elapsed() >= CLOSE_DRAIN_GRACE {
                                                ui.add_space(6.0);
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(
                                                            "Windows is still finishing the current operation.",
                                                        )
                                                        .size(12.0)
                                                        .color(MIST),
                                                    )
                                                    .wrap(),
                                                );
                                                ui.horizontal(|ui| {
                                                    if link(ui, "Close anyway", 13.0) {
                                                        c.close_guard =
                                                            Some(CloseGuardClick::CloseAnyway);
                                                    }
                                                });
                                            }
                                        }
                                        CloseGuard::Idle | CloseGuard::ReadyToClose => {}
                                    }
                                });
                            });
                    },
                );
            });
    }

    #[cfg(test)]
    fn apply(&mut self, c: Clicks) {
        self.apply_with_ctx(c, None);
    }

    fn apply_with_ctx(&mut self, c: Clicks, ctx: Option<&egui::Context>) {
        if let Some(action) = c.close_guard {
            match action {
                CloseGuardClick::KeepRunning => {
                    if matches!(self.close_guard, CloseGuard::Prompt) {
                        self.close_guard = CloseGuard::Idle;
                    }
                }
                CloseGuardClick::StopAndClose => {
                    if let CleanState::Running {
                        cancel, stopping, ..
                    } = &mut self.clean_state
                    {
                        cancel.store(true, Relaxed);
                        *stopping = true;
                    }
                    if self.retry.is_some() {
                        self.cancel_retry();
                    }
                    if self.has_guarded_work() {
                        self.close_guard = CloseGuard::Draining {
                            started: Instant::now(),
                        };
                        if let Some(ctx) = ctx {
                            ctx.request_repaint();
                        }
                    } else {
                        self.close_guard = CloseGuard::ReadyToClose;
                        if let Some(ctx) = ctx {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                }
                CloseGuardClick::CloseAnyway => {
                    if matches!(self.close_guard, CloseGuard::Draining { .. }) {
                        self.force_close_anyway(ctx);
                    }
                }
            }
        }
        // The question names an amount; any change to what it covers withdraws it.
        let selection_changed = c.toggle_check.is_some()
            || c.group_box.is_some()
            || c.personal.is_some()
            || c.drive.is_some_and(|d| d != self.drive_sel);
        if selection_changed && matches!(self.clean_state, CleanState::Confirm) {
            self.clean_state = CleanState::Idle;
        }
        if selection_changed {
            self.last_clean = None;
        }
        if !matches!(self.clean_state, CleanState::Confirm) {
            self.retry_only = None;
        }
        match c.clean {
            Some(CleanClick::Ask)
                if matches!(self.clean_state, CleanState::Idle)
                    && self.clean_blocker().is_none() =>
            {
                self.clean_state = CleanState::Confirm
            }
            Some(CleanClick::Cancel) if matches!(self.clean_state, CleanState::Confirm) => {
                self.clean_state = CleanState::Idle
            }
            Some(CleanClick::Confirm)
                if matches!(self.clean_state, CleanState::Confirm) && !selection_changed =>
            {
                self.start_cleaning()
            }
            Some(CleanClick::Stop) => {
                if let CleanState::Running {
                    cancel, stopping, ..
                } = &mut self.clean_state
                {
                    cancel.store(true, Relaxed);
                    *stopping = true;
                }
            }
            _ => {}
        }
        if let Some(i) = c.retry_clean {
            if matches!(self.clean_state, CleanState::Idle)
                && self.retry.is_none()
                && self.findings.get(i).is_some_and(Finding::cleanable)
                && !selection_changed
                && self.finding_drive_of(i) == self.drive_sel
                && matches!(self.outcome.get(i), Some(Some(Err(why))) if why.can_retry_inline())
            {
                self.retry_only = Some(i);
                self.clean_state = CleanState::Confirm;
            }
        }
        if let Some(i) = c.toggle_check {
            // What Mopper never cleans, or already cleaned, can't be selected.
            self.checked[i] = !self.checked[i] && self.is_row_selectable(i);
        }
        if let Some(i) = c.toggle_open {
            if c.scroll_to_open {
                if let Some(f) = self.findings.get(i) {
                    let d = self.finding_drive_of(i);
                    if d != self.drive_sel {
                        self.drive_sel = d;
                        self.open_folder.clear();
                    }
                    let first_size = match &self.outcome[i] {
                        Some(Ok(r)) => r.measured,
                        _ => f.reclaimable(),
                    };
                    if first_size < SMALL_ROW {
                        self.show_more[f.group as usize] = true;
                    }
                }
                self.open_row = Some(i);
                self.open_kept = false;
                self.scroll_to_row = Some(i);
            } else {
                self.open_row = if self.open_row == Some(i) {
                    None
                } else {
                    Some(i)
                };
                self.open_kept = false;
            }
        }
        if c.kept {
            self.open_kept = !self.open_kept;
        }
        if let Some(pk) = c.personal {
            if !self.include_personal.remove(&pk) && self.findings[pk.0].cleanable() {
                self.include_personal.insert(pk);
            }
        }
        if let Some(g) = c.group_box {
            // The group box ticks verified, recommended, uncleaned items only.
            let idx: Vec<usize> = self
                .on_drive(g)
                .into_iter()
                .filter(|&i| self.findings[i].default_selected() && self.is_row_selectable(i))
                .collect();
            let all = idx.iter().all(|&i| self.checked[i]);
            for i in idx {
                self.checked[i] = !all;
            }
        }
        if let Some(g) = c.show_more {
            self.show_more[g as usize] = !self.show_more[g as usize];
        }
        if c.managed {
            self.managed_open = !self.managed_open;
        }
        if c.dismiss_directions {
            self.directions = None;
        }
        if let Some(d) = c.directions {
            self.directions = if self.directions == Some(d) {
                None
            } else {
                Some(d)
            };
        }
        if let Some(t) = c.tool {
            platform::open_tool(t);
        }
        if let Some(p) = c.explorer {
            platform::show_in_explorer(&p);
        }
        if let Some(p) = c.folder {
            // Clicking the open folder closes it; clicking another opens that one.
            self.open_folder = if self.open_folder == p {
                p[..p.len() - 1].to_vec()
            } else {
                p
            };
        }
        if c.largest_all {
            self.largest_all = !self.largest_all;
        }
        if let Some(p) = c.folder_children_all {
            if !self.folder_children_all.remove(&p) {
                self.folder_children_all.insert(p);
            }
        }
        if let Some(d) = c.drive {
            if d != self.drive_sel {
                self.drive_sel = d;
                self.open_folder.clear();
                self.largest_all = false;
                self.folder_children_all.clear();
                self.open_row = None;
                self.scroll_to_row = None;
            }
        }
        if let Some(d) = c.scan_drive {
            if let Some(s) = self.drives.get_mut(d) {
                if matches!(
                    s.status,
                    DriveStatus::NotScanned | DriveStatus::Failed(_) | DriveStatus::Stopped
                ) && self.scan.commands.send(Command::ScanDrive(d)).is_ok()
                {
                    s.status = DriveStatus::Queued;
                    s.tree = DirNode {
                        name: s.info.root.display().to_string(),
                        ..Default::default()
                    };
                    s.root_files.clear();
                    s.denied.clear();
                    self.scans_running += 1;
                    self.stopping_scan = false;
                }
            }
        }
        if c.details {
            self.details_open = !self.details_open;
        }
        if c.stop_scan {
            self.stop_scan();
        }
        if c.scan_again {
            self.scan_again();
        }
        if let Some((key, text)) = c.copy {
            if let Some(ctx) = ctx {
                ctx.copy_text(text);
                ctx.request_repaint_after(COPIED_FOR);
            }
            self.copied = Some((key, Instant::now()));
        }
        if c.retry {
            self.start_retry();
        }
        if c.retry_cancel {
            self.cancel_retry();
        }
        if c.history_on {
            self.turn_history_on();
        }
        if c.history_forget {
            self.forget_history();
        }
        if c.history_open {
            self.history.open = !self.history.open;
        }
        if c.history_open_folder {
            if let Some(dir) = &self.history.dir {
                platform::show_in_explorer(dir);
            }
        }
        if c.history_retry {
            self.retry_history();
        }
        let mut visible_apps_dirty = false;
        if c.apps_open {
            self.apps_open = !self.apps_open;
            self.apps_query.clear();
            self.apps_sort = AppSort::Largest;
            self.apps_sizes_updated = false;
            if self.apps_open {
                // Listed once, as it opens: rows don't move while you read.
                self.apps_view = self.app_rows();
                self.apps_all = false;
            }
            self.apps_view_rev = self.apps_view_rev.wrapping_add(1);
            visible_apps_dirty = true;
        }
        if c.apps_all {
            self.apps_all = !self.apps_all;
            visible_apps_dirty = true;
        }
        if let Some(q) = c.apps_query {
            self.apps_query = q;
            visible_apps_dirty = true;
        }
        if let Some(s) = c.apps_sort {
            self.apps_sort = s;
            if s == AppSort::Largest && self.apps_sizes_updated {
                self.sort_apps_view_largest();
                self.apps_sizes_updated = false;
            }
            visible_apps_dirty = true;
        }
        if c.apps_sort_by_size {
            self.sort_apps_view_largest();
            self.apps_sort = AppSort::Largest;
            self.apps_sizes_updated = false;
            visible_apps_dirty = true;
        }
        if let Some(r) = c.uninstall_ask {
            self.ask_uninstall(r);
            visible_apps_dirty = true;
        }
        if c.uninstall_go {
            self.go_uninstall();
        }
        if c.uninstall_stop {
            if let Some(job) = self
                .uninstall
                .as_mut()
                .filter(|j| matches!(j.stage, Stage::Waiting { .. }))
            {
                job.stage = Stage::Note {
                    text: format!("Stopped waiting while Windows still lists {}. If you uninstall it later, Scan again finds what it left.", job.app.name),
                    action: Some(RecoveryAction::ScanAgain),
                };
            }
        }
        if c.uninstall_check {
            self.check_uninstall_again();
        }
        if c.uninstall_close && !self.uninstall_busy() {
            self.uninstall = None;
            visible_apps_dirty = true;
        }
        if visible_apps_dirty {
            self.sync_visible_apps();
        }
        if c.uninstall_clean {
            self.clean_left();
        }
        if c.choose_folder {
            self.start_pick_folder();
        }
        if let Some(path) = c.inspect {
            self.open_inspect(path, false);
        }
        if c.inspect_confirm {
            if let Some(path) = self.inspected.as_ref().map(|i| i.root_path.clone()) {
                self.open_inspect(path, true);
            }
        }
        if c.inspect_close {
            self.close_inspect();
        }
        if let Some(child) = c.inspect_child {
            if let Some(insp) = self.inspected.as_mut() {
                insp.rel_path.push(child);
                insp.show_all = false;
                insp.cache = None;
                insp.refresh_big_files();
            }
        }
        if let Some(target) = c.inspect_breadcrumb {
            self.navigate_breadcrumb(target);
        }
        if c.inspect_show_all {
            if let Some(insp) = self.inspected.as_mut() {
                insp.show_all = !insp.show_all;
            }
        }
    }

    // ------------------------------------------------------------ header --

    fn header(&self, ui: &mut Ui, c: &mut Clicks) {
        let rect = ui.max_rect();
        let p = &ui.painter().clone();
        let y = rect.center().y;
        // Small tank mark and title anchored on the left.
        let mark = Rect::from_min_size(Pos2::new(rect.min.x, y - 9.0), Vec2::new(14.0, 18.0));
        p.rect_filled(
            Rect::from_min_max(Pos2::new(mark.min.x, mark.center().y), mark.max),
            3.0,
            WATER,
        );
        p.rect_stroke(
            mark,
            3.0,
            Stroke::new(2.0, OUTLINE),
            egui::StrokeKind::Inside,
        );
        let name = p.text(
            Pos2::new(rect.min.x + 24.0, y),
            Align2::LEFT_CENTER,
            "Mopper",
            FontId::new(15.0, semi()),
            FOAM,
        );

        // Reserve a fixed slot for Scan again immediately to the right of Mopper whenever idle.
        let mut left_end = name.max.x;
        if self.can_scan_again() {
            let lg = p.layout_no_wrap(
                "Scan again".into(),
                FontId::proportional(13.0),
                Color32::PLACEHOLDER,
            );
            let lr = Rect::from_min_size(
                Pos2::new(name.max.x + 25.0, y - lg.size().y / 2.0),
                lg.size(),
            );
            let hit = min_target_rect(lr, 4.0, rect);
            let r = link_in_rect(
                ui,
                hit,
                ui.scope_id().with("scan-again"),
                "Scan again",
                "Scan again",
                13.0,
                SHALLOWS,
                true,
                None,
            );
            if r.clicked() {
                c.scan_again = true;
            }
            left_end = hit.max.x;
        }

        // Confirmation pill anchored on the right.
        let pill_text = if crate::rules::DECISION_25 {
            "Cleans only when you confirm"
        } else {
            "Cleans the thumbnail cache only"
        };
        let g = p.layout_no_wrap(pill_text.into(), FontId::proportional(12.0), MIST);
        let pill = Rect::from_min_size(
            Pos2::new(rect.max.x - g.size().x - 20.0, y - 11.0),
            Vec2::new(g.size().x + 20.0, 22.0),
        );
        p.rect_stroke(
            pill,
            11.0,
            Stroke::new(1.0, OUTLINE),
            egui::StrokeKind::Inside,
        );
        p.galley(Pos2::new(pill.min.x + 10.0, y - g.size().y / 2.0), g, MIST);
        // Measure right-side Stop geometry before status layout, then register
        // interactions left-to-right (scan-again -> status-live -> stop-scan -> ro).
        let mut right_edge = pill.min.x - 14.0;
        let stop_scan = (self.scans_running > 0 && !self.restarting)
            .then(|| {
                let stop_label = if self.stopping_scan {
                    "Stopping"
                } else {
                    "Stop"
                };
                let stop_color = if self.stopping_scan { MIST } else { SHALLOWS };
                let stop_g =
                    p.layout_no_wrap(stop_label.into(), FontId::proportional(13.0), stop_color);
                let stop_r = Rect::from_min_size(
                    Pos2::new(right_edge - stop_g.size().x, y - stop_g.size().y / 2.0),
                    stop_g.size(),
                );
                (stop_r.min.x >= name.max.x + 24.0).then(|| {
                    right_edge = stop_r.min.x - 10.0;
                    (stop_label, stop_color, stop_g, stop_r)
                })
            })
            .flatten();
        // Status clauses fit whole inside the measured gap between left controls and the pill.
        let status_room = (right_edge - (left_end + 25.0)).max(0.0);
        let parts = self.status_parts();
        let full_status = parts.join(" · ");
        let status_phase = self.status_phase();
        if let Some(sg) = fit_parts_tabular(p, &parts, 13.0, MIST, status_room) {
            let sr = Align2::RIGHT_CENTER.anchor_size(Pos2::new(right_edge, y), sg.size());
            let clipped = sg.text() != full_status;
            p.galley(sr.min, sg, MIST);
            let status_rect = if clipped { sr.expand(2.0) } else { sr };
            let status_resp = ui.interact(
                status_rect,
                ui.scope_id().with("status-live"),
                if clipped {
                    Sense::focusable_noninteractive()
                } else {
                    Sense::hover()
                },
            );
            a11y::live_status_throttled(
                &status_resp,
                status_phase,
                &full_status,
                if status_phase == 1 { 3.0 } else { 0.0 },
            );
            if clipped {
                paint_focus_ring(ui, status_rect, 4.0, &status_resp);
                accessible_tooltip(&status_resp, &full_status);
            }
        } else if !full_status.is_empty() {
            let status_resp = ui.interact(
                Rect::from_min_size(Pos2::new(pill.min.x - 14.0, y), Vec2::ZERO),
                ui.scope_id().with("status-live"),
                Sense::hover(),
            );
            a11y::live_status_throttled(
                &status_resp,
                status_phase,
                &full_status,
                if status_phase == 1 { 3.0 } else { 0.0 },
            );
        }
        if let Some((stop_label, stop_color, stop_g, stop_r)) = stop_scan {
            p.galley(stop_r.min, stop_g, stop_color);
            let stop_sense = if self.stopping_scan {
                Sense::hover()
            } else {
                Sense::click()
            };
            let stop_hit = stop_r.expand(4.0);
            let stop_resp = ui.interact(stop_hit, ui.scope_id().with("stop-scan"), stop_sense);
            a11y::button(&stop_resp, stop_label, !self.stopping_scan, None);
            if !self.stopping_scan {
                let stop_resp = stop_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                paint_focus_ring(ui, stop_hit, 4.0, &stop_resp);
                if stop_resp.clicked() {
                    c.stop_scan = true;
                }
            }
        }
        let pill_resp = ui.interact(
            pill,
            ui.scope_id().with("ro"),
            Sense::focusable_noninteractive(),
        );
        paint_focus_ring(ui, pill, 11.0, &pill_resp);
        accessible_tooltip(
            &pill_resp,
            if crate::rules::DECISION_25 {
                "Mopper deletes for good only caches the app or Windows rebuilds. Everything else it cleans goes to the Recycle Bin, and your own files inside a leftover stay unless you include them. Nothing is cleaned until you confirm in the bar at the bottom."
            } else {
                "This build deletes only File Explorer's thumbnail and icon cache, and only after you confirm. Everything else is read-only."
            },
        );
        let animate_sweep = self.sweep_animated(ui.ctx());
        let (sweep_alpha, sweep_phase) = self.active_sweep(ui.ctx());
        if sweep_alpha > 0.001 {
            let edge = Rect::from_min_max(
                Pos2::new(rect.min.x - 16.0, rect.max.y - 2.0),
                Pos2::new(rect.max.x + 16.0, rect.max.y),
            );
            paint_progress_edge(ui.painter(), edge, sweep_phase, sweep_alpha, !animate_sweep);
        }
    }

    fn status_phase(&self) -> u8 {
        if self
            .drives
            .iter()
            .any(|d| matches!(d.status, DriveStatus::Scanning(_)))
        {
            return 1;
        }
        match self.drives.get(self.drive_sel).map(|d| &d.status) {
            Some(DriveStatus::Done(_)) => 2,
            Some(DriveStatus::NotScanned) => 3,
            Some(DriveStatus::Failed(_)) => 4,
            Some(DriveStatus::Stopped) => 5,
            _ => 0,
        }
    }

    fn status_parts(&self) -> Vec<String> {
        let c = &self.scan.progress.counters;
        if let Some(d) = self
            .drives
            .iter()
            .find(|d| matches!(d.status, DriveStatus::Scanning(_)))
        {
            let secs = match d.status {
                DriveStatus::Scanning(t) => t.elapsed().as_secs(),
                _ => 0,
            };
            let mut parts = vec![format!(
                "Scanning {} · {} files · {} s",
                d.letter(),
                fmt_count(c.files.load(Relaxed)),
                secs
            )];
            match (self.pace_reason)() {
                crate::pace::INPUT => parts.push("going slower while you use the PC".into()),
                crate::pace::DISK => {
                    parts.push("going slower while another app writes to disk".into())
                }
                _ => {}
            }
            return parts;
        }
        let Some(sel) = self.drives.get(self.drive_sel) else {
            return if self.phase.is_empty() {
                vec![]
            } else {
                vec![self.phase.clone()]
            };
        };
        match &sel.status {
            DriveStatus::Done(s) => {
                let mut parts = vec![format!(
                    "{} · {} files · {:.0} s",
                    sel.letter(),
                    fmt_count(sel.tree.files),
                    s
                )];
                let others: Vec<String> = self
                    .drives
                    .iter()
                    .enumerate()
                    .filter(|(i, d)| *i != self.drive_sel && d.scanned())
                    .map(|(_, d)| d.letter())
                    .collect();
                match others.len() {
                    0 => {}
                    1 => parts.push(format!("{} done", others[0])),
                    _ => parts.push(format!(
                        "{} and {} done",
                        others[..others.len() - 1].join(", "),
                        others[others.len() - 1]
                    )),
                }
                parts
            }
            DriveStatus::Stopped if sel.tree.files > 0 => vec![format!(
                "{} · {} files · stopped",
                sel.letter(),
                fmt_count(sel.tree.files)
            )],
            DriveStatus::Stopped => vec![format!("{} · stopped", sel.letter())],
            DriveStatus::NotScanned => vec![format!("{} not scanned", sel.letter())],
            DriveStatus::Queued => vec![format!("Scanning {}…", sel.letter())],
            DriveStatus::Failed(_) => vec![format!("{} couldn't be read", sel.letter())],
            _ => {
                if self.phase.is_empty() {
                    vec![]
                } else {
                    vec![self.phase.clone()]
                }
            }
        }
    }

    // -------------------------------------------------------------- dock --

    #[cfg(test)]
    fn dock(&self, ui: &mut Ui, c: &mut Clicks) {
        self.dock_with(ui, c, self.selection());
    }

    fn dock_with(&self, ui: &mut Ui, c: &mut Clicks, sel: Sel) {
        let rect = ui.max_rect();
        let y = rect.center().y;
        let letter = self
            .drives
            .get(self.drive_sel)
            .map(|d| d.letter())
            .unwrap_or_default();
        let free = self
            .drives
            .get(self.drive_sel)
            .map(|d| d.info.free)
            .unwrap_or(0);
        // What the button cleans, by disposition.
        let (now, rec) = (sel.can_now, sel.can_rec);
        let running = matches!(self.clean_state, CleanState::Running { .. });
        let stopping = matches!(self.clean_state, CleanState::Running { stopping: true, .. });
        let confirm = matches!(self.clean_state, CleanState::Confirm);
        let clean_block = self.clean_blocker();

        let label = if running {
            "Cleaning…".to_string()
        } else if confirm {
            match (now, rec) {
                (n, 0) => format!("Delete {} for good", amount(n)),
                (0, r) => format!("Recycle {}", amount(r)),
                (n, r) => format!("Delete {} · Recycle {}", amount(n), amount(r)),
            }
        } else {
            match (now, rec) {
                (0, 0) if sel.all() == 0 => "Nothing selected".to_string(),
                // Ticked, but nothing this build cleans: the button names the
                // disposition and stays off (decision 14).
                (0, 0) => match (sel.now, sel.rec) {
                    (n, 0) => format!("Free ~{} now", amount(n)),
                    (0, r) => format!("Recycle {}", amount(r)),
                    (n, r) => format!("Free ~{} now · Recycle {}", amount(n), amount(r)),
                },
                (n, 0) => format!("Clean {} now", amount(n)),
                (0, r) => format!("Recycle {}", amount(r)),
                (n, r) => format!("Free {} now · Recycle {}", amount(n), amount(r)),
            }
        };
        let enabled = clean_block.is_none() && now + rec > 0;
        let p = ui.painter().clone();
        let g = p.layout_no_wrap(
            label.clone(),
            FontId::new(15.0, semi()),
            if enabled { FOAM } else { MIST },
        );
        let b = Rect::from_min_size(
            Pos2::new(rect.max.x - g.size().x - 40.0, y - 22.0),
            Vec2::new(g.size().x + 40.0, 44.0),
        );
        let mut right_edge = b.min.x;

        // Compute right-side button rects right-to-left without calling ui.interact,
        // then paint and register interactions strictly left-to-right
        // (dock-status -> dock-recovery -> Stop / Scan again / Cancel -> Clean).
        let stop_clean = running.then(|| {
            let stop_label = if stopping { "Stopping" } else { "Stop" };
            let sg = p.layout_no_wrap(
                stop_label.into(),
                FontId::proportional(15.0),
                if stopping { MIST } else { FOAM },
            );
            let sb = Rect::from_min_size(
                Pos2::new(b.min.x - 12.0 - sg.size().x - 32.0, y - 22.0),
                Vec2::new(sg.size().x + 32.0, 44.0),
            );
            right_edge = sb.min.x;
            (stop_label, sg, sb)
        });
        let cancel_rect = confirm.then(|| {
            let cg = p.layout_no_wrap("Cancel".into(), FontId::proportional(15.0), FOAM);
            let cb = Rect::from_min_size(
                Pos2::new(b.min.x - 12.0 - cg.size().x - 32.0, y - 22.0),
                Vec2::new(cg.size().x + 32.0, 44.0),
            );
            right_edge = cb.min.x;
            cb
        });
        // The result stays until the selection changes.
        let done = self
            .last_clean
            .as_ref()
            .filter(|l| l.drive == self.drive_sel && !running);
        // After cleaning, the numbers on screen are what's left of the last
        // scan; Scan again measures afresh.
        let scan_rect = (done.is_some() && !confirm).then(|| {
            let can = self.can_scan_again();
            let sg = p.layout_no_wrap(
                "Scan again".into(),
                FontId::proportional(15.0),
                if can { FOAM } else { MIST },
            );
            let sb = Rect::from_min_size(
                Pos2::new(right_edge - 12.0 - sg.size().x - 32.0, y - 22.0),
                Vec2::new(sg.size().x + 32.0, 44.0),
            );
            right_edge = sb.min.x;
            (sb, can)
        });
        // Everything left of the buttons must fit beside them: lower-priority
        // parts are dropped whole, never cut, so no amount is ever hidden.
        let room = (right_edge - 16.0 - rect.min.x).max(0.0);
        let (primary_opts, secondary, caution) = if confirm {
            // The question names what can't be undone, in Caution, where it
            // can't be crowded out (decision 24).
            let warn = match (now, rec) {
                (_, 0) => vec![
                    "Can't be undone".to_string(),
                    "never more than shown".into(),
                    "rebuilt when needed".into(),
                ],
                (0, _) => vec![
                    "You can restore it from the Recycle Bin".to_string(),
                    "a full Bin deletes its oldest items".into(),
                ],
                (n, r) => vec![
                    format!("{} can't be undone", amount(n)),
                    format!("{} can be restored from the Bin", amount(r)),
                ],
            };
            (
                vec![
                    format!("{} selected on {letter}", amount(now + rec)),
                    format!("{} selected", amount(now + rec)),
                    amount(now + rec),
                ],
                warn,
                true,
            )
        } else if running {
            let (d, r) = self.progress();
            let so_far = match (d, r) {
                (0, 0) => vec!["Starting…".to_string()],
                (d, 0) => vec![format!("Deleted {} so far", amount(d))],
                (0, r) => vec![format!("Recycled {} so far", amount(r))],
                (d, r) => vec![
                    format!("Deleted {} · recycled {} so far", amount(d), amount(r)),
                    format!("Deleted {} so far", amount(d)),
                ],
            };
            let (total, d) = self.cleaning().unwrap_or((now + rec, self.drive_sel));
            let on = self.drives.get(d).map(|d| d.letter()).unwrap_or_default();
            (
                vec![
                    format!("Cleaning {} on {on}", amount(total)),
                    format!("Cleaning {}", amount(total)),
                ],
                so_far,
                false,
            )
        } else if let Some(l) = done {
            let (a, b) = result_lines(l, &letter, free);
            let mut opts = vec![a];
            if l.stopped {
                opts.push("Stopped partway".into());
            } else if l.deleted > 0 && l.recycled > 0 {
                opts.push(format!(
                    "Freed {} · recycled {}",
                    amount(l.deleted),
                    amount(l.recycled)
                ));
            } else if l.deleted > 0 {
                opts.push(format!("Freed {}", amount(l.deleted)));
            } else if l.recycled > 0 {
                opts.push(format!("Recycled {} on {letter}", amount(l.recycled)));
                opts.push(format!("Recycled {}", amount(l.recycled)));
            } else {
                opts.push("Nothing cleaned".into());
            }
            (opts, b, false)
        } else if sel.all() == 0 {
            (
                vec![
                    format!("Nothing selected on {letter}"),
                    "Nothing selected".into(),
                ],
                vec!["Tick what you want cleaned".to_string()],
                false,
            )
        } else {
            // What clicking would do, not what is merely ticked.
            let mut parts = vec![format!(
                "{letter} would have about {} free",
                amount(free + now)
            )];
            if rec > 0 {
                parts.push(format!("{} more after you empty the Bin", amount(rec)));
            }
            (
                vec![
                    format!("{} selected on {letter}", amount(sel.all())),
                    format!("{} selected", amount(sel.all())),
                ],
                parts,
                false,
            )
        };
        let primary_full = primary_opts.first().map(String::as_str).unwrap_or("");
        let live_text = if secondary.is_empty() {
            primary_full.to_string()
        } else {
            format!("{primary_full}. {}", secondary.join(". "))
        };
        let primary_font = FontId::new(15.0, semi());
        let mut primary = fit_candidate(&p, &primary_opts, primary_font.clone(), FOAM, room);
        if primary.size().x > room && room > 0.0 {
            primary = p.layout(primary.text().to_string(), primary_font, FOAM, room);
        }
        let sec_color = if caution { CAUTION } else { MIST };
        let mut kept_actions: Vec<(RecoveryAction, Arc<egui::Galley>)> = Vec::new();
        let mut actions_w = 0.0f32;
        if let Some(l) = done.filter(|_| !confirm) {
            let mut candidates: Vec<RecoveryAction> = Vec::new();
            if let Some(idx) = l.first_issue {
                if l.refused > 0 || l.left > 0 || l.problems > 0 {
                    candidates.push(RecoveryAction::OpenFinding(idx));
                }
            }
            if l.recycled > 0 {
                candidates.push(RecoveryAction::Tool(WinTool::RecycleBin));
            }
            if !candidates.is_empty() {
                let base_w = secondary.first().map_or(0.0, |s| {
                    p.layout_no_wrap(s.clone(), FontId::proportional(13.0), sec_color)
                        .size()
                        .x
                });
                let sep_w = p
                    .layout_no_wrap(" · ".into(), FontId::proportional(13.0), MIST)
                    .size()
                    .x;
                for action in candidates {
                    let ag = p.layout_no_wrap(
                        action.label().into(),
                        FontId::proportional(13.0),
                        SHALLOWS,
                    );
                    let need = if kept_actions.is_empty() { 12.0 } else { sep_w } + ag.size().x;
                    if base_w + actions_w + need <= room {
                        actions_w += need;
                        kept_actions.push((action, ag));
                    }
                }
            }
        }
        let sec_room = (room - actions_w).max(0.0);
        let secondary = dock_detail(&p, &secondary, sec_color, sec_room, confirm);
        let sec_w = secondary.as_ref().map_or(0.0, |g| g.size().x);
        let left_w = primary.size().x.max(sec_w + actions_w);
        let gap = if secondary.is_some() || !kept_actions.is_empty() {
            if primary.rows.len() > 1 {
                2.0
            } else {
                3.0
            }
        } else {
            0.0
        };
        let sec_h = secondary.as_ref().map_or_else(
            || kept_actions.first().map_or(0.0, |(_, ag)| ag.size().y),
            |g| g.size().y,
        );
        let total_h = primary.size().y + gap + sec_h;
        let top = (y - total_h / 2.0).max(rect.min.y + 2.0);
        let primary_h = primary.size().y;
        p.galley(Pos2::new(rect.min.x, top), primary, FOAM);
        let sec_y = top + primary_h + gap;
        if let Some(g) = secondary {
            p.galley(Pos2::new(rect.min.x, sec_y), g, sec_color);
        }
        let status_rect = Rect::from_min_size(rect.min, Vec2::new(room.max(1.0), rect.height()));
        let status_resp = ui.interact(
            status_rect,
            ui.scope_id().with("dock-status"),
            Sense::hover(),
        );
        let dock_phase = if confirm {
            1
        } else if running {
            2
        } else if done.is_some() {
            3
        } else {
            0
        };
        if confirm || done.is_some_and(|l| l.stopped) {
            a11y::live_alert_throttled(&status_resp, dock_phase, &live_text, 0.0);
        } else if running {
            a11y::live_status_throttled(&status_resp, dock_phase, &live_text, 2.0);
        } else {
            a11y::live_status_throttled(&status_resp, dock_phase, &live_text, 0.0);
        }
        if !kept_actions.is_empty() {
            let sec_mid_y = sec_y + sec_h / 2.0;
            let mut ax = rect.min.x + sec_w;
            for (idx, (action, ag)) in kept_actions.into_iter().enumerate() {
                if idx == 0 {
                    if sec_w > 0.0 {
                        ax += 12.0;
                    }
                } else {
                    let sg = p.layout_no_wrap(" · ".into(), FontId::proportional(13.0), MIST);
                    let sw = sg.size().x;
                    p.galley(Pos2::new(ax, sec_mid_y - sg.size().y / 2.0), sg, MIST);
                    ax += sw;
                }
                let lr =
                    Rect::from_min_size(Pos2::new(ax, sec_mid_y - ag.size().y / 2.0), ag.size());
                p.galley(lr.min, ag, SHALLOWS);
                let hit = lr.expand(4.0);
                let r = ui.interact(
                    hit,
                    ui.scope_id().with(("dock-recovery", idx)),
                    Sense::click(),
                );
                paint_focus_ring(ui, hit, 4.0, &r);
                a11y::link(&r, action.label());
                if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    action.trigger(c);
                }
                ax = lr.max.x;
            }
        }
        if let Some((stop_label, sg, sb)) = stop_clean {
            p.rect_stroke(
                sb,
                8.0,
                Stroke::new(1.0, if stopping { SHORE } else { OUTLINE }),
                egui::StrokeKind::Inside,
            );
            p.galley(sb.center() - sg.size() / 2.0, sg, MIST);
            let sr = ui.interact(
                sb,
                ui.scope_id().with("stop-clean"),
                if stopping {
                    Sense::hover()
                } else {
                    Sense::click()
                },
            );
            a11y::button(&sr, stop_label, !stopping, None);
            if !stopping {
                let sr = sr.on_hover_cursor(egui::CursorIcon::PointingHand);
                paint_focus_ring(ui, sb, 8.0, &sr);
                if sr.clicked() {
                    c.clean = Some(CleanClick::Stop);
                }
            }
        }
        if let Some((sb, can)) = scan_rect {
            let scan_desc = self.scan_again_blocker();
            let r = button_in_rect(
                ui,
                sb,
                ui.scope_id().with("scan-again"),
                "Scan again",
                false,
                can,
                scan_desc,
            );
            if can {
                if r.clicked() {
                    c.scan_again = true;
                }
            } else {
                accessible_tooltip(&r, scan_desc.unwrap());
            }
        }
        if let Some(cb) = cancel_rect {
            if button_in_rect(
                ui,
                cb,
                ui.scope_id().with("cancel"),
                "Cancel",
                false,
                true,
                None,
            )
            .clicked()
            {
                c.clean = Some(CleanClick::Cancel);
            }
        }
        let clean_desc =
            clean_block.or_else(|| (!enabled && sel.later() > 0).then_some(LATER_BUILD));
        let r = button_in_rect(ui, b, dock_clean_id(), &label, enabled, enabled, clean_desc);
        if let Some(desc) = clean_desc {
            accessible_tooltip(&r, desc);
        }
        if enabled && r.clicked() {
            c.clean = Some(if confirm {
                CleanClick::Confirm
            } else {
                CleanClick::Ask
            });
            if !confirm {
                // Move focus to Cancel so a double-tap cannot confirm deletion by mistake.
                ui.ctx()
                    .memory_mut(|m| m.request_focus(ui.scope_id().with("cancel")));
            }
        }

        // A note beside the button, only when there's room for all of it.
        let note = if confirm || running || done.is_some() {
            None
        } else if sel.later() > 0 && sel.can() > 0 {
            Some(format!(
                "{} · the other {} stays",
                LATER_SHORT,
                amount(sel.later())
            ))
        } else if sel.later() > 0 {
            Some(LATER_SHORT.to_string())
        } else {
            match (now, rec) {
                (0, 0) => None,
                (_, 0) => Some("Deleted for good · rebuilt when needed".into()),
                (0, _) => Some("To the Recycle Bin · frees space once emptied".into()),
                _ => Some("Caches deleted for good · the rest recycled".into()),
            }
        };
        if let Some(n) = note {
            let ng = p.layout_no_wrap(n, FontId::proportional(12.0), MIST);
            if left_w + 24.0 + ng.size().x <= room {
                p.galley(
                    Pos2::new(right_edge - 16.0 - ng.size().x, y - ng.size().y / 2.0),
                    ng,
                    MIST,
                );
            }
        }
        let animate_sweep = self.sweep_animated(ui.ctx());
        let dock_fade = if self.viewport_focused_and_visible(ui.ctx()) {
            self.motion().projection_fade()
        } else {
            0.0
        };
        let dock_alpha = motion::animate_bool(
            ui.ctx(),
            Id::unique("mopper_dock_sweep"),
            running,
            dock_fade,
        );
        if dock_alpha > 0.001 {
            let edge = Rect::from_min_max(
                Pos2::new(rect.min.x - 16.0, rect.min.y),
                Pos2::new(rect.max.x + 16.0, rect.min.y + 2.0),
            );
            let phase = motion::sweep_phase(ui.ctx(), motion::SWEEP_CYCLE_S);
            paint_progress_edge(&p, edge, phase, dock_alpha, !animate_sweep);
        }
    }

    // ------------------------------------------------------- left column --

    #[cfg(test)]
    fn left_column(&self, ui: &mut Ui, c: &mut Clicks) {
        self.left_column_with(ui, c, self.selection());
    }

    fn left_column_with(&self, ui: &mut Ui, c: &mut Clicks, sel: Sel) {
        let Some(d) = self.drives.get(self.drive_sel) else {
            ui.label(RichText::new("Looking for drives…").color(MIST));
            return;
        };
        let now = sel.can_now;
        ui.spacing_mut().item_spacing.y = 0.0;
        let headline = if d.info.total > 0 {
            format!("{} free", amount(d.info.free))
        } else {
            match &d.status {
                DriveStatus::Failed(_) => "Unavailable".into(),
                DriveStatus::Scanning(_) | DriveStatus::Queued => "Checking…".into(),
                _ => "Not scanned".into(),
            }
        };
        ui.label(
            RichText::new(headline)
                .size(28.0)
                .family(display())
                .color(FOAM),
        );
        let after = if now > 0 {
            format!("about {} after cleaning", amount(d.info.free + now))
        } else if d.info.total == 0 && matches!(d.status, DriveStatus::NotScanned) {
            "Space checked when you scan".into()
        } else {
            " ".into()
        };
        ui.label(
            RichText::new(after)
                .size(13.0)
                .color(if now > 0 { SHALLOWS } else { MIST }),
        );
        ui.add_space(14.0);

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            let drawn = self.tank(ui, d, now, Vec2::new(88.0, 320.0));
            ui.vertical(|ui| {
                ui.set_width(198.0);
                self.largest(ui, d, c);
            });
            let _ = drawn;
        });
        ui.add_space(8.0);
        legend(ui);
        let px = 316.0 * now as f32 / d.info.total.max(1) as f32;
        let cap = if d.info.total == 0 {
            format!("{} · {}", d.letter(), kind_name(d.info.kind))
        } else if now > 0 && px < 1.0 {
            format!(
                "{} · a {} change is too small to draw",
                d.letter(),
                amount(now)
            )
        } else {
            format!("{} · {} capacity", d.letter(), amount(d.info.total))
        };
        ui.add_space(2.0);
        ui.label(RichText::new(cap).size(12.0).color(MIST));
        ui.add_space(16.0);
        self.other_drives(ui, c);
        self.unlisted_note(ui);
    }

    /// Known folders Mopper can't reach through any drive listed here, e.g.
    /// AppData redirected to `\\server\share`. Without this they would be
    /// missing from the list with no word why.
    fn unlisted_note(&self, ui: &mut Ui) {
        if self.unlisted.is_empty() {
            return;
        }
        let names: Vec<&str> = self.unlisted.iter().map(|u| u.0).collect();
        let names = match names.as_slice() {
            [one] => one.to_string(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
            [] => String::new(),
        };
        ui.add_space(12.0);
        ui.label(
            RichText::new(format!("Not counted: {names}"))
                .size(13.0)
                .color(CAUTION),
        );
        ui.add_space(2.0);
        let one = self.unlisted.len() == 1;
        for (name, path) in &self.unlisted {
            let at = if one {
                format!("It's at {}.", path.display())
            } else {
                format!("{name} is at {}.", path.display())
            };
            small_wrapped(ui, &at, 0.0);
        }
        let why = if one {
            "That isn't on any drive listed here, so Mopper doesn't read it: nothing there is counted or cleaned."
        } else {
            "Those aren't on any drive listed here, so Mopper doesn't read them: nothing there is counted or cleaned."
        };
        small_wrapped(ui, why, 0.0);
    }

    /// The tank: Windows' measured occupancy (layered depth gradient) and the
    /// level after the current selection (translucent reclaimable zone + dashed
    /// projection line). Both ease with cubic ease-out and settle to idle.
    fn tank(&self, ui: &mut Ui, d: &DriveState, now: u64, size: Vec2) -> Rect {
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let p = ui.painter();
        let inner = rect.shrink(2.0);
        let total = d.info.total.max(1) as f32;
        let used = d.info.total.saturating_sub(d.info.free) as f32;
        let ctx = ui.ctx();
        let m = self.motion();
        let base_id = ui.scope_id().with(("tank", self.drive_sel));
        let target = inner.height() * used / total;
        let water_h = motion::animate_f32(ctx, base_id.with("level"), target, m.tank_level());
        p.rect_filled(inner, 4.0, DEEP);
        let top = (inner.max.y - water_h).clamp(inner.min.y, inner.max.y);
        let water_rect = Rect::from_min_max(Pos2::new(inner.min.x, top), inner.max);
        if water_rect.height() > 0.5 {
            paint_vgradient_3(
                p,
                water_rect,
                WATER,
                blend(WATER, CURRENT, 0.55),
                blend(CURRENT, DEEP, 0.72),
                0.42,
            );
        }

        let raw_proj = inner.height() * now as f32 / total;
        let has_proj = raw_proj >= 1.0;
        let proj_alpha =
            motion::animate_bool(ctx, base_id.with("proj_vis"), has_proj, m.projection_fade());
        let proj_last_id = base_id.with("proj_last");
        let proj_target = if has_proj {
            ctx.data_mut(|data| data.insert_temp(proj_last_id, raw_proj));
            raw_proj
        } else {
            ctx.data(|data| data.get_temp::<f32>(proj_last_id))
                .unwrap_or(0.0)
        };
        let proj_h = motion::animate_f32(ctx, base_id.with("proj_h"), proj_target, m.tank_level());
        if proj_alpha > 0.001 && proj_h >= 0.5 {
            let y = (top + proj_h).clamp(top, inner.max.y);
            let zone = Rect::from_min_max(Pos2::new(inner.min.x, top), Pos2::new(inner.max.x, y));
            if zone.height() > 0.5 {
                paint_vgradient(
                    p,
                    zone,
                    SHALLOWS.gamma_multiply(0.28 * proj_alpha),
                    SHALLOWS.gamma_multiply(0.14 * proj_alpha),
                );
            }
            p.extend(Shape::dashed_line(
                &[Pos2::new(inner.min.x, y), Pos2::new(inner.max.x, y)],
                Stroke::new(2.0, SHALLOWS.gamma_multiply(proj_alpha)),
                6.0,
                4.0,
            ));
        }

        p.line_segment(
            [
                Pos2::new(inner.min.x, top + 1.0),
                Pos2::new(inner.max.x, top + 1.0),
            ],
            Stroke::new(2.0, FOAM),
        );
        let animate_sweep = self.sweep_animated(ctx);
        let (sweep_alpha, sweep_phase) = self.active_sweep(ctx);
        if sweep_alpha > 0.001 {
            let surf = Rect::from_min_max(
                Pos2::new(inner.min.x, top),
                Pos2::new(inner.max.x, (top + 2.5).min(inner.max.y)),
            );
            paint_progress_edge(p, surf, sweep_phase, sweep_alpha, !animate_sweep);
        }
        for k in 1..=4 {
            let y = inner.max.y - inner.height() * k as f32 / 5.0;
            p.line_segment(
                [Pos2::new(inner.min.x, y), Pos2::new(inner.min.x + 8.0, y)],
                Stroke::new(1.0, FOAM.gamma_multiply(0.75)),
            );
        }
        p.rect_stroke(
            rect,
            6.0,
            Stroke::new(2.0, OUTLINE),
            egui::StrokeKind::Inside,
        );
        rect
    }

    /// Largest folders (and big root files) by file size, opening in place.
    fn largest(&self, ui: &mut Ui, d: &DriveState, c: &mut Clicks) {
        let letter = d.letter();
        let title = match &d.status {
            DriveStatus::Stopped => format!("Largest on {letter} · stopped"),
            DriveStatus::Done(_) => format!("Largest on {letter} · file sizes"),
            DriveStatus::Queued | DriveStatus::Scanning(_) => {
                format!("Largest on {letter} · so far")
            }
            DriveStatus::NotScanned | DriveStatus::Failed(_) => format!("Largest on {letter}"),
        };
        ui.label(RichText::new(title).size(12.0).color(MIST));
        ui.add_space(4.0);
        match &d.status {
            DriveStatus::NotScanned => {
                ui.label(RichText::new("Not scanned yet").size(13.0).color(MIST));
                ui.add_space(4.0);
                if link(ui, &format!("Scan {letter}"), 13.0) {
                    c.scan_drive = Some(self.drive_sel);
                }
                return;
            }
            DriveStatus::Failed(reason) => {
                ui.add(egui::Label::new(RichText::new(reason).size(13.0).color(MIST)).wrap());
                ui.add_space(4.0);
                if link(ui, "Try scanning again", 13.0) {
                    c.scan_drive = Some(self.drive_sel);
                }
                return;
            }
            DriveStatus::Stopped
            | DriveStatus::Queued
            | DriveStatus::Scanning(_)
            | DriveStatus::Done(_) => {}
        }
        let mut items: Vec<(String, u64, bool, u32)> = d
            .tree
            .children
            .iter()
            .map(|n| (n.name.clone(), n.bytes, true, n.unreadable))
            .collect();
        items.extend(
            d.root_files
                .iter()
                .filter(|f| f.1 >= 1 << 30)
                .map(|f| (f.0.clone(), f.1, false, 0)),
        );
        items.sort_by_key(|a| std::cmp::Reverse(a.1));
        if items.is_empty() {
            match &d.status {
                DriveStatus::Queued | DriveStatus::Scanning(_) => {
                    ui.label(RichText::new("Scanning…").size(13.0).color(MIST));
                }
                DriveStatus::Done(_) => {
                    ui.label(RichText::new("No large folders.").size(13.0).color(MIST));
                }
                DriveStatus::NotScanned | DriveStatus::Failed(_) => unreachable!(),
                DriveStatus::Stopped => {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(RichText::new("Scan stopped").size(13.0).color(MIST));
                        ui.label(RichText::new("·").size(13.0).color(MIST));
                        if link(ui, &format!("Scan {letter}"), 13.0) {
                            c.scan_drive = Some(self.drive_sel);
                        }
                    });
                }
            }
        } else {
            let m = self.motion();
            const ROOT_LIMIT: usize = 5;
            let visible = if self.largest_all {
                items.len()
            } else {
                items.len().min(ROOT_LIMIT)
            };
            for (name, bytes, is_dir, unreadable) in &items[..visible] {
                let path = vec![name.clone()];
                let open = *is_dir && self.open_folder.first() == Some(name);
                let disc_id = Id::unique(("folder_disc", self.drive_sel, &path));
                let chev_t = if *is_dir {
                    motion::animate_bool(ui.ctx(), disc_id.with("chev"), open, m.chevron())
                } else {
                    0.0
                };
                if folder_row(
                    ui,
                    FolderRow {
                        name,
                        bytes: *bytes,
                        partial: *unreadable > 0,
                        can_open: *is_dir,
                        open,
                        openness: chev_t,
                        depth: 0,
                    },
                ) && *is_dir
                {
                    c.folder = Some(path.clone());
                }
                if *unreadable > 0 {
                    small_note(
                        ui,
                        &format!(
                            "{unreadable} folder{} couldn't be read",
                            if *unreadable == 1 { "" } else { "s" }
                        ),
                        22.0,
                    );
                }
                if *is_dir {
                    reveal(ui, disc_id, open, m.disclosure(), |ui| {
                        self.folder_detail(ui, d, &path, c, 1);
                    });
                }
            }
            if items.len() > ROOT_LIMIT {
                let text = if self.largest_all {
                    "Show fewer".to_string()
                } else {
                    let hidden = &items[ROOT_LIMIT..];
                    let hidden_bytes: u64 = hidden.iter().map(|item| item.1).sum();
                    format!("Show {} more · {}", hidden.len(), amount(hidden_bytes))
                };
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    if link(ui, &text, 12.0) {
                        c.largest_all = true;
                    }
                });
            }
        }
        ui.add_space(10.0);
        if self.picker.is_some() {
            ui.label(RichText::new("Choosing folder…").size(13.0).color(MIST));
        } else if link(ui, "Choose folder…", 13.0) {
            c.choose_folder = true;
        }
        ui.label(
            RichText::new("or drag any folder here")
                .size(12.0)
                .color(MIST),
        );
        self.retry_block(ui, c);
    }

    /// Folders Windows didn't let Mopper read (decision 20): offer to
    /// measure just those as administrator, and say what came of it.
    fn retry_block(&self, ui: &mut Ui, c: &mut Clicks) {
        if let Some(r) = &self.retry {
            ui.add_space(6.0);
            let total = r.jobs.len();
            let unit = if total == 1 { "folder" } else { "folders" };
            let status = format!(
                "Measuring as administrator · {} of {} {unit}…",
                r.done, total
            );
            let status_resp = small_wrapped(ui, &status, 0.0);
            a11y::live_status(&status_resp, &status);
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let cancel_label = if r.cancelling {
                    "Cancelling…"
                } else {
                    "Cancel"
                };
                let cancel_w = ui
                    .painter()
                    .layout_no_wrap(cancel_label.into(), FontId::proportional(12.0), SHALLOWS)
                    .size()
                    .x;
                let bar_w = (ui.available_width() - cancel_w - 10.0).max(40.0);
                let (bar_rect, _) = ui.allocate_exact_size(Vec2::new(bar_w, 6.0), Sense::hover());
                let p = ui.painter();
                p.rect_filled(bar_rect, 3.0, DEEP);
                p.rect_stroke(
                    bar_rect,
                    3.0,
                    Stroke::new(1.0, RETRY_TRACK_STROKE),
                    egui::StrokeKind::Inside,
                );
                let frac = if total == 0 {
                    0.0
                } else {
                    (r.done as f32 / total as f32).clamp(0.0, 1.0)
                };
                if frac > 0.0 {
                    let fill_w = (bar_rect.width() * frac).max(4.0).min(bar_rect.width());
                    p.rect_filled(
                        Rect::from_min_size(bar_rect.min, Vec2::new(fill_w, bar_rect.height())),
                        3.0,
                        SHALLOWS,
                    );
                }
                if r.cancelling {
                    ui.label(RichText::new(cancel_label).size(12.0).color(MIST));
                } else if link(ui, cancel_label, 12.0) {
                    c.retry_cancel = true;
                }
            });
        } else if self.can_retry() {
            ui.add_space(6.0);
            if link(ui, "Retry as administrator", 13.0) {
                c.retry = true;
            }
            small_wrapped(ui, "Measures only the folders Windows refused. Windows asks first; Mopper changes nothing.", 0.0);
        }
        if let Some(n) = &self.retry_note {
            ui.add_space(4.0);
            let r = small_wrapped(ui, n, 0.0);
            a11y::live_status(&r, n);
        }
    }

    /// Populates missing folder explanations for the active `open_folder`
    /// chain (up to depth 3) on the selected drive and evicts inactive entries.
    fn sync_folder_explanations(&mut self) {
        if self.apps_loaded != self.folder_explanations_apps_loaded {
            self.folder_explanations.clear();
            self.folder_explanations_apps_loaded = self.apps_loaded;
        }
        let Some(d) = self.drives.get(self.drive_sel) else {
            self.folder_explanations.clear();
            return;
        };
        if self.open_folder.is_empty() {
            self.folder_explanations.clear();
            return;
        }
        let depth = self.open_folder.len().min(3);
        let mut active: [Option<PathBuf>; 3] = [None, None, None];
        let mut full = d.info.root.clone();
        for (idx, seg) in self.open_folder.iter().take(depth).enumerate() {
            full.push(seg);
            if node_at(&d.tree, &self.open_folder[..=idx]).is_none() {
                break;
            }
            active[idx] = Some(full.clone());
        }
        self.folder_explanations
            .retain(|k, _| active.iter().flatten().any(|p| p == k));
        let cx = knowledge::Context {
            dirs: &self.dirs,
            apps: &self.apps,
            apps_loaded: self.apps_loaded,
        };
        for path in active.into_iter().flatten() {
            self.folder_explanations
                .entry(path)
                .or_insert_with_key(|p| knowledge::explain(p, false, &cx));
        }
    }

    /// Populates or refreshes the cached explanation and breadcrumb paths for
    /// `self.inspected` when the current path, file stage, or `apps_loaded`
    /// changes.
    fn sync_inspected_cache(&mut self) {
        let Some(insp) = self.inspected.as_mut() else {
            return;
        };
        let path = insp.current_path();
        let is_file = matches!(insp.stage, InspectStage::File { .. });
        let apps_loaded = self.apps_loaded;
        if insp
            .cache
            .as_ref()
            .is_some_and(|c| c.path == path && c.is_file == is_file && c.apps_loaded == apps_loaded)
        {
            return;
        }
        let cx = knowledge::Context {
            dirs: &self.dirs,
            apps: &self.apps,
            apps_loaded,
        };
        let explanation = knowledge::explain(&path, is_file, &cx);
        let crumbs = platform::ancestor_paths(&path);
        insp.cache = Some(InspectedCache {
            path,
            is_file,
            apps_loaded,
            explanation,
            crumbs,
        });
    }

    fn folder_detail(
        &self,
        ui: &mut Ui,
        d: &DriveState,
        path: &[String],
        c: &mut Clicks,
        depth: usize,
    ) {
        let Some(node) = node_at(&d.tree, path) else {
            return;
        };
        let indent = 22.0 + 10.0 * (depth as f32 - 1.0);
        let mut full = d.info.root.clone();
        for s in path {
            full.push(s);
        }
        let fallback;
        let ex = match self.folder_explanations.get(&full) {
            Some(ex) => ex,
            None => {
                let cx = knowledge::Context {
                    dirs: &self.dirs,
                    apps: &self.apps,
                    apps_loaded: self.apps_loaded,
                };
                fallback = knowledge::explain(&full, false, &cx);
                &fallback
            }
        };
        if !ex.badge.is_empty() {
            let color = match ex.verdict {
                knowledge::Verdict::Keep => SHALLOWS,
                knowledge::Verdict::Personal => SAFE,
                knowledge::Verdict::AppData => FOAM,
                knowledge::Verdict::Review => CAUTION,
            };
            ui.horizontal(|ui| {
                ui.add_space(indent);
                Frame::new()
                    .stroke(Stroke::new(1.0, color))
                    .corner_radius(10.0)
                    .inner_margin(Margin::symmetric(8, 1))
                    .show(ui, |ui| {
                        ui.label(RichText::new(&ex.badge).size(12.0).color(color));
                    });
            });
            ui.add_space(2.0);
        }
        if !ex.consequence.is_empty() {
            ui.horizontal_top(|ui| {
                ui.add_space(indent);
                let label =
                    egui::Label::new(RichText::new(&ex.consequence).size(12.0).color(FOAM)).wrap();
                if ex.evidence.is_empty() {
                    ui.add(label);
                } else {
                    let resp = ui.add(label.sense(Sense::focusable_noninteractive()));
                    accessible_tooltip(
                        &resp,
                        &format!("{}\n\n{}", ex.badge, ex.evidence.join("\n")),
                    );
                }
            });
            ui.add_space(2.0);
        }
        for line in &ex.evidence {
            ui.horizontal_top(|ui| {
                ui.add_space(indent);
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(RichText::new("·").size(12.0).color(MIST));
                ui.add(egui::Label::new(RichText::new(line).size(12.0).color(MIST)).wrap());
            });
        }
        if !ex.evidence.is_empty() {
            ui.add_space(2.0);
        }
        if ex.verdict == knowledge::Verdict::Personal {
            small_note(ui, "Your own files. Mopper never selects these.", indent);
        }
        let m = self.motion();
        const SUBFOLDER_LIMIT: usize = 6;
        let show_all = self.folder_children_all.contains(path);
        let visible = if show_all {
            node.children.len()
        } else {
            node.children.len().min(SUBFOLDER_LIMIT)
        };
        let can_open = depth < 3;
        for child in &node.children[..visible] {
            let mut p = path.to_vec();
            p.push(child.name.clone());
            let open = can_open && self.open_folder.starts_with(&p);
            let disc_id = Id::unique(("folder_disc", self.drive_sel, &p));
            let chev_t = if can_open {
                motion::animate_bool(ui.ctx(), disc_id.with("chev"), open, m.chevron())
            } else {
                0.0
            };
            if folder_row(
                ui,
                FolderRow {
                    name: &child.name,
                    bytes: child.bytes,
                    partial: child.unreadable > 0,
                    can_open,
                    open,
                    openness: chev_t,
                    depth,
                },
            ) && can_open
            {
                c.folder = Some(p.clone());
            }
            if can_open {
                reveal(ui, disc_id, open, m.disclosure(), |ui| {
                    self.folder_detail(ui, d, &p, c, depth + 1);
                });
            }
        }
        if node.children.len() > SUBFOLDER_LIMIT {
            let text = if show_all {
                "Show fewer".to_string()
            } else {
                let hidden = &node.children[SUBFOLDER_LIMIT..];
                let hidden_bytes: u64 = hidden.iter().map(|ch| ch.bytes).sum();
                format!("Show {} more · {}", hidden.len(), amount(hidden_bytes))
            };
            ui.horizontal(|ui| {
                ui.add_space(indent);
                if link(ui, &text, 12.0) {
                    c.folder_children_all = Some(path.to_vec());
                }
            });
            ui.add_space(2.0);
        }
        if node.other_bytes > 0 {
            folder_row(
                ui,
                FolderRow {
                    name: "Files and small folders",
                    bytes: node.other_bytes,
                    partial: false,
                    can_open: false,
                    open: false,
                    openness: 0.0,
                    depth,
                },
            );
        }
        ui.horizontal(|ui| {
            ui.add_space(indent);
            if link(ui, "Inspect", 12.0) {
                c.inspect = Some(full.clone());
            }
            ui.label(RichText::new("·").size(12.0).color(MIST));
            if link(ui, "Show in Explorer", 12.0) {
                c.explorer = Some(full.clone());
            }
        });
        ui.add_space(4.0);
    }

    fn other_drives(&self, ui: &mut Ui, c: &mut Clicks) {
        for (i, d) in self.drives.iter().enumerate() {
            if i == self.drive_sel {
                continue;
            }
            match drive_row(ui, i, d) {
                DriveRowAction::Scan => c.scan_drive = Some(i),
                DriveRowAction::Select => c.drive = Some(i),
                DriveRowAction::None => {}
            }
        }
    }

    // ------------------------------------------------------- narrow strip --

    #[cfg(test)]
    fn narrow_strip(&self, ui: &mut Ui, c: &mut Clicks) {
        self.narrow_strip_with(ui, c, self.selection());
    }

    fn narrow_strip_with(&self, ui: &mut Ui, c: &mut Clicks, sel: Sel) {
        let Some(d) = self.drives.get(self.drive_sel) else {
            return;
        };
        let central_h = ui.available_height();
        let now = sel.can_now;
        ui.horizontal_top(|ui| {
            let (r, _) = ui.allocate_exact_size(Vec2::new(44.0, 68.0), Sense::hover());
            mini_tank(ui.painter(), r, d);
            ui.add_space(10.0);
            ui.vertical(|ui| {
                let row_w = ui.available_width();
                let link_text = if self.details_open {
                    "Hide drive details"
                } else {
                    "Drive details"
                };
                let link_w = ui
                    .painter()
                    .layout_no_wrap(link_text.into(), FontId::proportional(13.0), SHALLOWS)
                    .size()
                    .x;
                let left_w = (row_w - link_w - 22.0).max(120.0);
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(
                        Vec2::new(left_w, 0.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_width(left_w);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(10.0, 2.0);
                                let headline = if d.info.total > 0 {
                                    format!("{} free", amount(d.info.free))
                                } else {
                                    match &d.status {
                                        DriveStatus::Failed(_) => "Unavailable".into(),
                                        DriveStatus::Scanning(_) | DriveStatus::Queued => {
                                            "Checking…".into()
                                        }
                                        _ => "Not scanned".into(),
                                    }
                                };
                                ui.label(
                                    RichText::new(headline)
                                        .size(28.0)
                                        .family(display())
                                        .color(FOAM),
                                );
                                let after = if now > 0 {
                                    format!(
                                        "about {} after cleaning · {}",
                                        amount(d.info.free + now),
                                        d.letter()
                                    )
                                } else {
                                    d.letter()
                                };
                                ui.label(RichText::new(after).size(13.0).color(SHALLOWS));
                                if matches!(
                                    d.status,
                                    DriveStatus::NotScanned
                                        | DriveStatus::Failed(_)
                                        | DriveStatus::Stopped
                                ) {
                                    ui.label(RichText::new("·").size(13.0).color(MIST));
                                    if link(ui, &format!("Scan {}", d.letter()), 13.0) {
                                        c.scan_drive = Some(self.drive_sel);
                                    }
                                }
                            });
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_space(10.0);
                        if link(ui, link_text, 13.0) {
                            c.details = true;
                        }
                    });
                });
                if self.drives.len() > 1 {
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                        for (i, dr) in self.drives.iter().enumerate() {
                            let txt = if dr.info.total == 0 {
                                match &dr.status {
                                    DriveStatus::Failed(_) => {
                                        format!("{} unavailable", dr.letter())
                                    }
                                    DriveStatus::Scanning(_) | DriveStatus::Queued => {
                                        format!("{} checking…", dr.letter())
                                    }
                                    _ => format!("{} not scanned", dr.letter()),
                                }
                            } else if i == self.drive_sel {
                                format!("{} {} free", dr.letter(), amount(dr.info.free))
                            } else {
                                format!("{} {}", dr.letter(), amount(dr.info.free))
                            };
                            if chip(ui, &txt, i == self.drive_sel) {
                                c.drive = Some(i);
                            }
                        }
                    });
                }
            });
        });
        if self.details_open {
            ui.add_space(8.0);
            let reserve = if self.unlisted.is_empty() {
                216.0
            } else {
                268.0
            };
            let details_max_h = (central_h * 0.45).min((ui.available_height() - reserve).max(80.0));
            egui::ScrollArea::vertical()
                .id_salt("narrow-details")
                .max_height(details_max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let total_w = (ui.available_width() - 12.0).max(200.0);
                    let gap = 20.0;
                    let col_w = ((total_w - gap) / 2.0).max(160.0);
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        ui.vertical(|ui| {
                            ui.set_width(col_w);
                            self.largest(ui, d, c);
                        });
                        ui.vertical(|ui| {
                            ui.set_width(col_w);
                            self.other_drives(ui, c);
                        });
                    });
                });
        }
        // Shown without opening the details: it explains what the list lacks.
        self.unlisted_note(ui);
        ui.add_space(8.0);
        let r = ui.available_rect_before_wrap();
        ui.painter().line_segment(
            [
                Pos2::new(r.min.x - 16.0, r.min.y),
                Pos2::new(r.max.x + 6.0, r.min.y),
            ],
            Stroke::new(1.0, SHORE),
        );
        ui.add_space(4.0);
    }

    // ---------------------------------------------------------- checklist --

    fn checklist(&self, ui: &mut Ui, c: &mut Clicks, narrow: bool) {
        egui::ScrollArea::vertical()
            .id_salt("list")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.set_width(ui.available_width() - 6.0);
                if self.inspected.is_some() {
                    self.inspected_block(ui, c);
                    ui.add_space(10.0);
                }
                if let Some(d) = self.drives.get(self.drive_sel) {
                    if matches!(
                        d.status,
                        DriveStatus::NotScanned | DriveStatus::Failed(_) | DriveStatus::Stopped
                    ) {
                        self.drive_prompt_card(ui, d, c);
                        ui.add_space(10.0);
                    }
                }
                if matches!(self.history.state, history::Loaded::Unreadable(_))
                    || self.history.save_error.is_some()
                {
                    self.history_warning_card(ui, c);
                    ui.add_space(10.0);
                }
                let grew = self.grew_rows();
                if !grew.is_empty() {
                    self.grew_block(ui, &grew, c);
                    ui.add_space(10.0);
                }
                let managed = self.managed();
                if !managed.is_empty() {
                    self.managed_block(ui, &managed, c);
                    ui.add_space(10.0);
                }
                self.group(ui, Group::CachesTemp, c, narrow);
                ui.add_space(10.0);
                self.group(ui, Group::Leftovers, c, narrow);
                ui.add_space(10.0);
                // Stays while open, so what an uninstalled last app left is shown.
                if self.apps_loaded && (self.apps_open || self.apps_count() > 0) {
                    self.apps_block(ui, c);
                    ui.add_space(10.0);
                }
                ui.add_space(6.0);
                self.history_block(ui, c);
                ui.add_space(16.0);
            });
    }

    /// *Inspected folder*: read-only, unlimited-depth inspection card at the
    /// top of the checklist (drag-and-drop, *Choose folder…*, or *Inspect*
    /// from *Largest on C:*). Information only: no checkboxes, never alters
    /// *Free now* totals.
    fn inspected_block(&self, ui: &mut Ui, c: &mut Clicks) {
        let Some(insp) = &self.inspected else { return };
        let current_path = insp.current_path();
        let is_file = matches!(insp.stage, InspectStage::File { .. });
        let fallback_ex;
        let fallback_crumbs;
        let (ex, crumbs) = match insp.cache.as_ref().filter(|c| {
            c.path == current_path && c.is_file == is_file && c.apps_loaded == self.apps_loaded
        }) {
            Some(cached) => (&cached.explanation, cached.crumbs.as_slice()),
            None => {
                let cx = knowledge::Context {
                    dirs: &self.dirs,
                    apps: &self.apps,
                    apps_loaded: self.apps_loaded,
                };
                fallback_ex = knowledge::explain(&current_path, is_file, &cx);
                fallback_crumbs = platform::ancestor_paths(&current_path);
                (&fallback_ex, fallback_crumbs.as_slice())
            }
        };
        let title = crumbs
            .last()
            .map(|(label, _)| label.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| current_path.display().to_string());

        let (size_str, size_color) = match &insp.stage {
            InspectStage::NeedConsent { .. } => ("Not measured".to_string(), MIST),
            InspectStage::Link => ("Link".to_string(), MIST),
            InspectStage::Error(_) => (String::new(), MIST),
            InspectStage::File { size } => (amount(*size), FOAM),
            InspectStage::Ready { .. } | InspectStage::Measuring { .. } => {
                match insp.current_node() {
                    Some(n) if n.unreadable > 0 => (format!("≥\u{a0}{}", amount(n.bytes)), FOAM),
                    Some(n) => (amount(n.bytes), FOAM),
                    None => ("Measuring…".to_string(), MIST),
                }
            }
        };

        Frame::new()
            .fill(DEEP)
            .stroke(Stroke::new(1.0, SHORE))
            .corner_radius(8.0)
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 6.0;

                // Row 1: Eyebrow label + Close link
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Inspected folder").size(12.0).color(MIST));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if link(ui, "Close", 13.0) {
                            c.inspect_close = true;
                        }
                    });
                });

                // Row 2: Clickable ancestor breadcrumbs (unlimited depth, wrapped cleanly)
                if !crumbs.is_empty() {
                    let last_idx = crumbs.len() - 1;
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(4.0, 2.0);
                        for (idx, (label, full_path)) in crumbs.iter().enumerate() {
                            if idx > 0 {
                                ui.label(RichText::new("›").size(12.0).color(MIST));
                            }
                            if idx == last_idx {
                                ui.label(RichText::new(label).size(12.0).color(FOAM));
                            } else {
                                let r = ui.add(
                                    egui::Label::new(RichText::new(label).size(12.0).color(MIST))
                                        .sense(Sense::click()),
                                );
                                if r.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if r.clicked() {
                                    c.inspect_breadcrumb = Some(full_path.clone());
                                }
                            }
                        }
                    });
                }

                // Row 3: Folder name + verdict badge + fixed 112 px size column
                let row_w = ui.available_width();
                let left_w = (row_w - SIZE_COL - 12.0).max(80.0);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    ui.allocate_ui_with_layout(
                        Vec2::new(left_w, 0.0),
                        egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
                        |ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
                            ui.add(egui::Label::new(RichText::new(&title).size(18.0).family(semi()).color(FOAM)).wrap());
                            if matches!(insp.stage, InspectStage::Ready { .. } | InspectStage::Measuring { .. } | InspectStage::File { .. }) {
                                Frame::new()
                                    .fill(CURRENT)
                                    .stroke(Stroke::new(1.0, SHORE))
                                    .corner_radius(4.0)
                                    .inner_margin(Margin::symmetric(8, 2))
                                    .show(ui, |ui| {
                                        ui.label(RichText::new(&ex.badge).size(11.0).color(MIST));
                                    });
                            }
                        },
                    );
                    ui.allocate_ui_with_layout(
                        Vec2::new(SIZE_COL, 24.0),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            if !size_str.is_empty() {
                                ui.label(RichText::new(&size_str).size(16.0).family(semi()).color(size_color));
                            }
                        },
                    );
                });

                // Stage-specific body
                match &insp.stage {
                    InspectStage::NeedConsent { drive_label, drive_kind } => {
                        let where_text = match (drive_label, drive_kind) {
                            (Some(lbl), Some(k)) => format!("This folder is on {lbl} ({}), which Mopper hasn't scanned.", kind_name(*k).to_lowercase()),
                            (Some(lbl), None) => format!("This folder is on {lbl}, which Mopper hasn't scanned."),
                            _ => "This folder isn't on a scanned drive.".to_string(),
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("{where_text} Measuring it reads only this folder and changes nothing."))
                                    .size(13.0)
                                    .color(MIST),
                            )
                            .wrap(),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if button(ui, "Measure this folder", true, true) {
                                c.inspect_confirm = true;
                            }
                        });
                    }
                    InspectStage::Link => {
                        ui.add(
                            egui::Label::new(
                                RichText::new("This folder is a symbolic link or junction. Mopper does not follow links so nothing is counted twice, and read zero files inside its target.")
                                    .size(13.0)
                                    .color(MIST),
                            )
                            .wrap(),
                        );
                    }
                    InspectStage::Error(msg) => {
                        ui.add(egui::Label::new(RichText::new(msg).size(13.0).color(CAUTION)).wrap());
                    }
                    InspectStage::File { .. } | InspectStage::Measuring { .. } | InspectStage::Ready { .. } => {
                        // Consequence first (decision 8)
                        ui.add(egui::Label::new(RichText::new(&ex.consequence).size(13.0).color(MIST)).wrap());

                        // Why Mopper thinks this (evidence box)
                        let node_opt = insp.current_node();
                        let extra_unreadable = node_opt.map_or(0, |n| n.unreadable);
                        if !ex.evidence.is_empty() || extra_unreadable > 0 {
                            Frame::new()
                                .fill(ABYSS)
                                .stroke(Stroke::new(1.0, SHORE))
                                .corner_radius(6.0)
                                .inner_margin(Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.spacing_mut().item_spacing.y = 3.0;
                                    ui.label(RichText::new("Why Mopper thinks this").size(12.0).family(semi()).color(FOAM));
                                    for line in &ex.evidence {
                                        ui.add(egui::Label::new(RichText::new(line).size(12.0).color(MIST)).wrap());
                                    }
                                    if extra_unreadable > 0 {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format!(
                                                    "{} couldn't be read, so this size is a lower bound.",
                                                    plural(extra_unreadable as u64, "folder", "folders")
                                                ))
                                                .size(12.0)
                                                .color(MIST),
                                            )
                                            .wrap(),
                                        );
                                    }
                                });
                        }

                        // Live progress while measuring
                        if let InspectStage::Measuring { preview, walk } = &insp.stage {
                            let files = walk.counters.files.load(Relaxed);
                            let status = if preview.is_some() {
                                format!("Showing cached overview while measuring exact contents… {} scanned", files_text(files))
                            } else {
                                format!("Measuring folder… {} scanned", files_text(files))
                            };
                            ui.label(RichText::new(status).size(12.0).color(MIST));
                        }

                        // Child folders, top direct files, and Files and small folders summary
                        if let Some(node) = node_opt {
                            let shown = if insp.show_all {
                                node.children.len()
                            } else {
                                node.children.len().min(INSPECT_CHILDREN_SHOWN)
                            };
                            let big_files: &[(String, u64)] = match &insp.stage {
                                InspectStage::Ready { big_files, .. } => big_files,
                                _ => &[],
                            };
                            let big_sum: u64 = big_files.iter().map(|(_, b)| *b).sum();
                            let rest_other = node.other_bytes.saturating_sub(big_sum);
                            let has_rows = !node.children.is_empty() || !big_files.is_empty() || rest_other > 0;
                            if has_rows {
                                ui.add_space(2.0);
                                let stride = 1.0 + 34.0 + 2.0 * ui.spacing().item_spacing.y;
                                let list_top = ui.cursor().min.y;
                                let clip = ui.clip_rect();
                                let (first, last) = if shown == 0 || !clip.is_positive() {
                                    (0, 0)
                                } else {
                                    let first = (((clip.min.y - list_top) / stride).floor() - 1.0)
                                        .max(0.0)
                                        as usize;
                                    let last = ((((clip.max.y - list_top) / stride).ceil() + 1.0)
                                        .max(0.0)
                                        as usize)
                                        .min(shown);
                                    (first.min(last), last)
                                };
                                if first > 0 {
                                    ui.add_space(first as f32 * stride);
                                }
                                for (idx, child) in node.children[first..last].iter().enumerate() {
                                    ui.push_id(first + idx, |ui| {
                                        hline(ui);
                                        let sz = if child.unreadable > 0 {
                                            format!("≥\u{a0}{}", amount(child.bytes))
                                        } else {
                                            amount(child.bytes)
                                        };
                                        if inspect_item_row(ui, &child.name, &sz, true) {
                                            c.inspect_child = Some(child.name.clone());
                                        }
                                    });
                                }
                                // Keep later auto ids (Show all, file rows, the
                                // checklist below) independent of how many rows
                                // scrolling left on screen: advance the counter as
                                // if every row had been drawn.
                                ui.skip_ahead_auto_ids(shown - (last - first));
                                if last < shown {
                                    ui.add_space((shown - last) as f32 * stride);
                                }
                                if node.children.len() > INSPECT_CHILDREN_SHOWN {
                                    hline(ui);
                                    ui.add_space(6.0);
                                    let label = if insp.show_all {
                                        "Show fewer".to_string()
                                    } else {
                                        format!("Show all {} folders", fmt_count(node.children.len() as u64))
                                    };
                                    if link(ui, &label, 12.0) {
                                        c.inspect_show_all = true;
                                    }
                                    ui.add_space(4.0);
                                }
                                for (fname, fbytes) in big_files {
                                    hline(ui);
                                    inspect_item_row(ui, fname, &amount(*fbytes), false);
                                }
                                if rest_other > 0 {
                                    hline(ui);
                                    inspect_item_row(ui, "Files and small folders", &amount(rest_other), false);
                                }
                            } else if matches!(insp.stage, InspectStage::Ready { .. }) {
                                ui.label(RichText::new("Empty folder.").size(12.0).color(MIST));
                            }
                        }
                    }
                }

                // Bottom action row: Show in Explorer (+ Inspect parent folder for dropped files)
                if !matches!(insp.stage, InspectStage::Error(_)) {
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        if link(ui, "Show in Explorer", 13.0) {
                            c.explorer = Some(current_path.clone());
                        }
                        if is_file {
                            if let Some(parent) = current_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                                ui.label(RichText::new("·").size(13.0).color(MIST));
                                if link(ui, "Inspect parent folder", 13.0) {
                                    c.inspect = Some(parent.to_path_buf());
                                }
                            }
                        }
                    });
                }
            });
    }

    /// In-place prompt at the top of the checklist when the selected drive
    /// hasn't been scanned yet (decision 7) or couldn't be read at the root.
    fn drive_prompt_card(&self, ui: &mut Ui, d: &DriveState, c: &mut Clicks) {
        let letter = d.letter();
        let (heading, heading_color, body, cta) = match &d.status {
            DriveStatus::NotScanned => (
                format!("{letter} hasn't been scanned yet"),
                FOAM,
                "USB and network drives are scanned only when you ask. Mopper reads sizes and folders only after you click Scan.",
                format!("Scan {letter}"),
            ),
            DriveStatus::Failed(reason) => (
                format!("{letter} couldn't be read"),
                CAUTION,
                reason.as_str(),
                "Try scanning again".to_string(),
            ),
            DriveStatus::Stopped => (
                format!("Scan of {letter} was stopped"),
                FOAM,
                "Mopper stopped before finishing this drive. Scan it again to see its folders, or use Scan again in the header for a full scan.",
                format!("Scan {letter}"),
            ),
            _ => return,
        };
        let is_failed = matches!(d.status, DriveStatus::Failed(_));
        let mut text_rect = Rect::NOTHING;
        Frame::new()
            .fill(DEEP)
            .stroke(Stroke::new(1.0, SHORE))
            .corner_radius(8.0)
            .inner_margin(Margin::symmetric(18, 14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let btn_w = ui
                    .painter()
                    .layout_no_wrap(cta.clone(), FontId::new(15.0, semi()), FOAM)
                    .size()
                    .x
                    + 40.0;
                let avail = ui.available_width();
                if avail >= btn_w + 220.0 {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 16.0;
                        let text_col = ui.vertical(|ui| {
                            ui.set_width((avail - btn_w - 16.0).max(160.0));
                            ui.spacing_mut().item_spacing.y = 4.0;
                            ui.label(
                                RichText::new(&heading)
                                    .size(15.0)
                                    .family(semi())
                                    .color(heading_color),
                            );
                            ui.add(
                                egui::Label::new(RichText::new(body).size(13.0).color(MIST)).wrap(),
                            );
                        });
                        text_rect = text_col.response.rect;
                        if button(ui, &cta, true, true) {
                            c.scan_drive = Some(self.drive_sel);
                        }
                    });
                } else {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        let h_resp = ui.label(
                            RichText::new(&heading)
                                .size(15.0)
                                .family(semi())
                                .color(heading_color),
                        );
                        let b_resp = ui.add(
                            egui::Label::new(RichText::new(body).size(13.0).color(MIST)).wrap(),
                        );
                        text_rect = h_resp.rect.union(b_resp.rect);
                        ui.add_space(6.0);
                        if button(ui, &cta, true, true) {
                            c.scan_drive = Some(self.drive_sel);
                        }
                    });
                }
            });
        if is_failed {
            let alert_text = if body.is_empty() {
                heading
            } else {
                format!("{heading}. {body}")
            };
            let alert_resp = ui.interact(
                text_rect,
                ui.scope_id().with("drive-prompt-alert"),
                Sense::hover(),
            );
            a11y::live_alert(&alert_resp, &alert_text);
        }
    }

    /// Inline Caution-accented warning card at the top of the checklist when
    /// `history.txt` can't be read or a history write failed.
    fn history_warning_card(&self, ui: &mut Ui, c: &mut Clicks) {
        let (title, body, show_forget, secondary_err, alert_phase) =
            match (&self.history.state, &self.history.save_error) {
                (history::Loaded::Unreadable(why), err) => {
                    let body = format!(
                    "Mopper found a history file it can't use: {why}. The file was left as it is."
                );
                    (
                        "History · can't be read",
                        body,
                        true,
                        err.as_deref(),
                        if err.is_some() { 2 } else { 1 },
                    )
                }
                (_, Some(err)) => (
                    "History · couldn't be saved",
                    err.clone(),
                    matches!(self.history.state, history::Loaded::On(_)),
                    None,
                    3,
                ),
                _ => return,
            };
        let mut text_rect = Rect::NOTHING;
        let resp = Frame::new()
            .fill(DEEP)
            .stroke(Stroke::new(1.0, SHORE))
            .corner_radius(8.0)
            .inner_margin(Margin {
                left: 16,
                right: 16,
                top: 12,
                bottom: 12,
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let title_r = ui.label(RichText::new(title).size(15.0).family(semi()).color(FOAM));
                ui.add_space(4.0);
                let body_r =
                    ui.add(egui::Label::new(RichText::new(&body).size(13.0).color(MIST)).wrap());
                text_rect = title_r.rect.union(body_r.rect);
                if let Some(err) = secondary_err {
                    ui.add_space(4.0);
                    let err_r =
                        ui.add(egui::Label::new(RichText::new(err).size(12.0).color(MIST)).wrap());
                    text_rect = text_rect.union(err_r.rect);
                }
                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 16.0;
                    if self.history.dir.is_some() && link(ui, "Open folder", 13.0) {
                        c.history_open_folder = true;
                    }
                    if link(ui, "Try again", 13.0) {
                        c.history_retry = true;
                    }
                    if show_forget && link(ui, "Forget history", 13.0) {
                        c.history_forget = true;
                    }
                });
            });
        let mut alert_text = format!("{title}. {body}");
        if let Some(err) = secondary_err.filter(|s| !s.is_empty()) {
            if alert_text.ends_with('.') {
                alert_text.push(' ');
            } else {
                alert_text.push_str(". ");
            }
            alert_text.push_str(err);
        }
        let alert_resp = ui.interact(
            text_rect,
            ui.scope_id().with("history-warning-alert"),
            Sense::hover(),
        );
        a11y::live_alert_throttled(&alert_resp, alert_phase, &alert_text, 0.0);
        let r = resp.response.rect;
        ui.painter().rect_filled(
            Rect::from_min_size(r.min, Vec2::new(3.0, r.height())),
            CornerRadius {
                nw: 8,
                sw: 8,
                ne: 0,
                se: 0,
            },
            CAUTION,
        );
    }

    /// Plain-English coverage note for standard folders and catalog findings
    /// skipped on the selected drive because Windows refused some subfolders.
    /// Uses only Mopper's built-in standard folder labels and counts — never
    /// raw folder paths from disk.
    fn coverage_note(&self) -> Option<String> {
        let skipped = self
            .history
            .skipped
            .iter()
            .find(|s| s.drive == self.drive_sel && !s.is_empty())?;
        let what = match (skipped.folders.is_empty(), skipped.findings) {
            (false, 0) => skipped.folders.join(", "),
            (false, n) => format!(
                "{}, plus {}",
                skipped.folders.join(", "),
                plural(n as u64, "cache item", "cache items")
            ),
            (true, n) => plural(n as u64, "cache item", "cache items"),
        };
        let mut msg = format!("Not tracked yet because Windows refused some subfolders: {what}.");
        if self.can_retry() {
            msg.push_str(" Use Retry as administrator to include complete sizes.");
        }
        Some(msg)
    }

    /// *What grew* (decision 19): growth since earlier days, from the
    /// history on this PC. Information only, like Windows-managed storage:
    /// no checkboxes, not a third cleanup group (decision 12).
    fn grew_block(&self, ui: &mut Ui, rows: &[&history::Change], c: &mut Clicks) {
        let now = (self.clock)();
        let first = rows[0].since;
        let same_day = rows
            .iter()
            .all(|r| r.cleaned_from.is_none() && (self.cal)(r.since) == (self.cal)(first));
        let since = if same_day {
            format!(" · since {}", history::date_text(first, now, self.cal))
        } else {
            " · since earlier scans".into()
        };
        let names: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        let names = match names.as_slice() {
            [one] => one.to_string(),
            [a, b] => format!("{a} and {b}"),
            [a, b, rest @ ..] => format!("{a}, {b} and {} more", rest.len()),
            [] => String::new(),
        };
        let subtitle = format!("{names} · from your history on this PC");
        let a11y_label = format!("What grew{since}, {names}");
        let header = CardHeader {
            title: "What grew",
            muted: &since,
            sub: &subtitle,
            size: None,
            a11y_label: &a11y_label,
        };
        if collapsible_card(ui, self.motion(), self.history.open, &header, |ui| {
            for r in rows {
                hline(ui);
                let width = ui.available_width();
                let title_w = 230.0;
                let cons_dx = 28.0 + title_w + 12.0;
                let cons_w = row_mid_width(width, cons_dx, 0.0);
                let date = history::date_text(r.since, now, self.cal);
                let text = match r.cleaned_from {
                    Some(_) => format!(
                        "Mopper cleaned it on {date}, leaving {}. {} now.",
                        amount(r.then),
                        amount(r.now)
                    ),
                    None => format!("{} on {date}, {} now.", amount(r.then), amount(r.now)),
                };
                let cons = (cons_w > ROW_MID_MIN_W).then(|| wrap_mist(ui, text.clone(), cons_w));
                let h = cons
                    .as_ref()
                    .map_or(ROW_H, |g| (g.size().y + 18.0).max(ROW_H));
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, h), Sense::hover());
                let p = ui.painter();
                let tg = trunc(p, &r.label, 15.0, FOAM, title_w, false);
                p.galley(
                    Pos2::new(rect.min.x + 28.0, rect.center().y - tg.size().y / 2.0),
                    tg,
                    FOAM,
                );
                if let Some(g) = cons {
                    p.galley(
                        Pos2::new(rect.min.x + cons_dx, rect.center().y - g.size().y / 2.0),
                        g,
                        MIST,
                    );
                }
                let delta = format!("+{}", amount(r.grew()));
                size_text(p, rect, &delta, FOAM);
                a11y::row_summary(&resp, &[&r.label, &text, &delta]);
            }
            if let Some(note) = self.coverage_note() {
                hline(ui);
                ui.add_space(8.0);
                small_wrapped(ui, &note, 28.0);
                if self.can_retry() {
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.add_space(28.0);
                        if link(ui, "Retry as administrator", 12.0) {
                            c.retry = true;
                        }
                    });
                }
                ui.add_space(8.0);
            }
        }) {
            c.history_open = true;
        }
    }

    /// How many apps *Installed apps* lists: what Settings › Apps lists
    /// with a way to uninstall it.
    fn apps_count(&self) -> usize {
        if self.apps_open {
            return self.apps_view.iter().filter(|r| !r.gone).count();
        }
        self.apps
            .iter()
            .filter(|a| a.removable && a.source != AppSource::Shortcut)
            .count()
    }

    fn visible_apps_cache_matches(&self, cache: &VisibleAppsCache) -> bool {
        cache.key.apps_view_rev == self.apps_view_rev
            && cache.key.apps_view_len == self.apps_view.len()
            && cache.key.apps_view_ptr == self.apps_view.as_ptr() as usize
            && cache.key.apps_sort == self.apps_sort
            && cache.key.apps_all == self.apps_all
            && cache.key.apps_query == self.apps_query
            && cache.key.uninstall_app.as_ref() == self.uninstall.as_ref().map(|j| &j.app)
    }

    fn visible_apps_key(&self) -> VisibleAppsKey {
        VisibleAppsKey {
            apps_view_rev: self.apps_view_rev,
            apps_view_len: self.apps_view.len(),
            apps_view_ptr: self.apps_view.as_ptr() as usize,
            apps_query: self.apps_query.clone(),
            apps_sort: self.apps_sort,
            apps_all: self.apps_all,
            uninstall_app: self.uninstall.as_ref().map(|j| j.app.clone()),
        }
    }

    /// Computes filtered and sorted indices into `apps_view` using precomputed
    /// lowercase row keys, keeping any active uninstall job visible.
    fn compute_visible_apps(&self) -> VisibleApps {
        let total = self.apps_view.len();
        let needle = self.apps_query.trim().to_lowercase();
        let filtering = !needle.is_empty();
        let job_row = self
            .uninstall
            .as_ref()
            .and_then(|j| self.apps_view.iter().position(|r| r.app == j.app));

        let mut indices: Vec<usize> = (0..total)
            .filter(|&k| {
                if !filtering {
                    return true;
                }
                let row = &self.apps_view[k];
                row.name_lower.contains(&needle) || row.publisher_lower.contains(&needle)
            })
            .collect();

        // Preserve `apps_view` snapshot order for `AppSort::Largest` so
        // in-place size backfills never reorder rows automatically (decision 12).
        match self.apps_sort {
            AppSort::Largest => {}
            AppSort::NameAsc => indices.sort_by(|&a, &b| {
                let (ra, rb) = (&self.apps_view[a], &self.apps_view[b]);
                ra.name_lower
                    .cmp(&rb.name_lower)
                    .then_with(|| ra.publisher_lower.cmp(&rb.publisher_lower))
                    .then_with(|| a.cmp(&b))
            }),
            AppSort::NameDesc => indices.sort_by(|&a, &b| {
                let (ra, rb) = (&self.apps_view[a], &self.apps_view[b]);
                rb.name_lower
                    .cmp(&ra.name_lower)
                    .then_with(|| rb.publisher_lower.cmp(&ra.publisher_lower))
                    .then_with(|| a.cmp(&b))
            }),
        }

        let matches = indices.len();
        let mut rows = if filtering || self.apps_all {
            indices
        } else {
            indices.into_iter().take(APPS_SHOWN).collect()
        };
        if let Some(jr) = job_row {
            if !rows.contains(&jr) {
                rows.push(jr);
            }
        }

        VisibleApps {
            rows,
            matches,
            total,
            filtering,
            job_row,
        }
    }

    /// Populates or refreshes `visible_apps_cache` when *Installed apps* is open
    /// and inputs have changed.
    fn sync_visible_apps(&mut self) {
        if !self.apps_open {
            self.visible_apps_cache = None;
            return;
        }
        if self
            .visible_apps_cache
            .as_ref()
            .is_some_and(|c| self.visible_apps_cache_matches(c))
        {
            return;
        }
        let visible = self.compute_visible_apps();
        let key = self.visible_apps_key();
        self.visible_apps_cache = Some(VisibleAppsCache { key, visible });
    }

    /// Borrows cached `VisibleApps` when valid, falling back to an on-demand
    /// computation when uninitialized or after direct field mutation in tests.
    fn visible_apps_cached(&self) -> std::borrow::Cow<'_, VisibleApps> {
        if let Some(cache) = &self.visible_apps_cache {
            if self.visible_apps_cache_matches(cache) {
                return std::borrow::Cow::Borrowed(&cache.visible);
            }
        }
        std::borrow::Cow::Owned(self.compute_visible_apps())
    }

    /// Filters and sorts indices into `apps_view` without mutating the
    /// underlying snapshot, keeping any active uninstall job visible.
    #[cfg(test)]
    fn visible_apps(&self) -> VisibleApps {
        self.visible_apps_cached().into_owned()
    }

    fn apps_toolbar(&self, ui: &mut Ui, visible: &VisibleApps, c: &mut Clicks) {
        let sort_item = |ui: &mut Ui, sort: AppSort, c: &mut Clicks| {
            let active = self.apps_sort == sort;
            if sort_link(ui, sort.label(), active) && !active {
                c.apps_sort = Some(sort);
            }
        };

        let search_controls = |ui: &mut Ui, input_w: f32, c: &mut Clicks| {
            let mut query = self.apps_query.clone();
            let has_text = !query.is_empty();
            Frame::new()
                .fill(ABYSS)
                .stroke(Stroke::new(1.0, SHORE))
                .corner_radius(6.0)
                .inner_margin(Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.set_min_height(MIN_TARGET);
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let clear_w = if has_text { 36.0 } else { 0.0 };
                        let edit_w = (input_w - clear_w).max(96.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut query)
                                .id_salt("apps_search")
                                .hint_text(
                                    RichText::new("Filter by name or publisher")
                                        .size(13.0)
                                        .color(MIST),
                                )
                                .font(FontId::proportional(13.0))
                                .text_color(FOAM)
                                .frame(Frame::NONE)
                                .desired_width(edit_w),
                        );
                        if has_text && link(ui, "Clear", 12.0) {
                            query.clear();
                        }
                    });
                });
            if query != self.apps_query {
                c.apps_query = Some(query);
            }
            if visible.filtering {
                let unit = if visible.total == 1 { "app" } else { "apps" };
                let summary = format!(
                    "{} of {} {unit}",
                    fmt_count(visible.matches as u64),
                    fmt_count(visible.total as u64)
                );
                ui.label(RichText::new(summary).size(12.0).color(MIST));
            }
        };

        Frame::new()
            .fill(DEEP)
            .inner_margin(Margin {
                left: 28,
                right: 40,
                top: 8,
                bottom: 8,
            })
            .show(ui, |ui| {
                let avail = ui.available_width();
                ui.set_width(avail);
                let wide_thresh = if self.apps_sizes_updated {
                    620.0
                } else {
                    520.0
                };
                let reserve = if self.apps_sizes_updated {
                    400.0
                } else {
                    310.0
                };
                if avail >= wide_thresh {
                    let input_w = 220.0f32.min((avail - reserve).max(150.0));
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        search_controls(ui, input_w, c);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 14.0;
                            for sort in AppSort::ALL.into_iter().rev() {
                                sort_item(ui, sort, c);
                            }
                            if self.apps_sizes_updated && link(ui, "Sort by size", 13.0) {
                                c.apps_sort_by_size = true;
                            }
                        });
                    });
                } else {
                    let input_w = (avail - 110.0).clamp(140.0, 240.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        search_controls(ui, input_w, c);
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 14.0;
                        for sort in AppSort::ALL {
                            sort_item(ui, sort, c);
                        }
                        if self.apps_sizes_updated && link(ui, "Sort by size", 13.0) {
                            c.apps_sort_by_size = true;
                        }
                    });
                }
            });
    }

    /// *Installed apps* (decision 27): uninstall an app with its own
    /// uninstaller, then clean what it left, all in place under its row.
    fn apps_block(&self, ui: &mut Ui, c: &mut Clicks) {
        let open = self.apps_open;
        let count = match self.apps_count() {
            0 => " · none left to uninstall".to_string(),
            1 => " · 1 app".to_string(),
            n => format!(" · {} apps", fmt_count(n as u64)),
        };
        let size = open
            .then(|| {
                let measured: u64 = self
                    .apps_view
                    .iter()
                    .filter(|r| !r.gone)
                    .filter_map(|r| r.size.map(|s| s.0))
                    .sum();
                (measured > 0).then(|| amount(measured))
            })
            .flatten();
        let line = "Uninstall one with its own uninstaller, then clean what it leaves behind";
        let a11y_label = format!("Installed apps{count}");
        let header = CardHeader {
            title: "Installed apps",
            muted: &count,
            sub: line,
            size: size.as_deref(),
            a11y_label: &a11y_label,
        };
        if collapsible_card(ui, self.motion(), open, &header, |ui| {
            let visible = self.visible_apps_cached();
            hline(ui);
            self.apps_toolbar(ui, &visible, c);
            if visible.filtering && visible.matches == 0 {
                hline(ui);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.set_min_height(MIN_TARGET);
                    ui.add_space(28.0);
                    ui.spacing_mut().item_spacing.x = 12.0;
                    let q = self.apps_query.trim();
                    ui.label(
                        RichText::new(format!("No apps match \"{q}\""))
                            .size(13.0)
                            .color(MIST),
                    );
                    if link(ui, "Clear search", 13.0) {
                        c.apps_query = Some(String::new());
                    }
                });
                ui.add_space(10.0);
            }
            let ready = (self.auto_done || self.scan_stopped)
                && self.scans_running == 0
                && !self.restarting;
            for &k in &visible.rows {
                let r = &self.apps_view[k];
                hline(ui);
                self.app_row(ui, k, r, ready, c);
                if visible.job_row == Some(k) {
                    self.uninstall_panel(ui, c);
                }
            }
            if !visible.filtering && self.apps_view.len() > APPS_SHOWN {
                hline(ui);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_space(28.0);
                    let t = if self.apps_all {
                        "Show fewer".to_string()
                    } else {
                        format!("Show all {}", fmt_count(self.apps_view.len() as u64))
                    };
                    if link(ui, &t, 13.0) {
                        c.apps_all = true;
                    }
                });
                ui.add_space(8.0);
            }
            if self
                .apps_view
                .iter()
                .any(|r| r.size.is_none() && !r.gone && !self.app_drive_pending(r))
            {
                hline(ui);
                ui.add_space(6.0);
                small_wrapped(
                    ui,
                    "Not measured: Windows doesn't say where the app is installed, it's on a drive Mopper hasn't scanned, or its folder is shared with other apps.",
                    28.0,
                );
                ui.add_space(6.0);
            }
        }) {
            c.apps_open = true;
        }
    }

    fn app_row(&self, ui: &mut Ui, k: usize, r: &AppRow, ready: bool, c: &mut Clicks) {
        let width = ui.available_width();
        let p = ui.painter();
        let cleaning_leftovers = self.cleaning_leftovers();
        let cleaning = matches!(self.clean_state, CleanState::Running { .. });
        let busy = self.uninstall_busy();
        let this = self.uninstall.as_ref().is_some_and(|j| j.app == r.app);
        let action = if r.gone
            || (this
                && !matches!(
                    self.uninstall.as_ref().map(|j| &j.stage),
                    Some(Stage::Note { .. } | Stage::StillListed { .. })
                )) {
            None
        } else if r.app.source == AppSource::Store {
            Some(WinTool::InstalledApps.label())
        } else {
            Some("Uninstall")
        };
        let lg = action
            .map(|a| p.layout_no_wrap(a.into(), FontId::proportional(13.0), Color32::PLACEHOLDER));
        let link_w = lg.as_ref().map_or(0.0, |g| g.size().x + 16.0);
        let title_w = 230.0f32.min(row_mid_width(width, 28.0, link_w).max(80.0));
        let tg = trunc(
            p,
            &r.app.name,
            15.0,
            if r.gone { MIST } else { FOAM },
            title_w,
            false,
        );
        let name_elided = tg.elided;
        let about = if r.gone {
            "Uninstalled".to_string()
        } else if r.app.source == AppSource::Store {
            "Microsoft Store app · uninstalled in Settings".to_string()
        } else {
            r.app.publisher.clone()
        };
        let about_x = 28.0 + title_w + 12.0;
        let about_w = row_mid_width(width, about_x, link_w);
        let mut about_elided = false;
        let ag = if about_w > ROW_MID_MIN_W && !about.is_empty() {
            let g = trunc(p, &about, 13.0, MIST, about_w, false);
            about_elided = g.elided;
            Some(g)
        } else {
            if !about.is_empty() {
                about_elided = true;
            }
            None
        };
        let tip = app_row_tooltip(&r.app.name, &about, name_elided, about_elided);
        let sense = if tip.is_some() {
            Sense::focusable_noninteractive()
        } else {
            Sense::hover()
        };
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, ROW_H + 8.0), sense);
        if tip.is_some() {
            paint_focus_ring(ui, rect, 4.0, &resp);
        }
        let p = ui.painter();
        p.galley(
            Pos2::new(rect.min.x + 28.0, rect.center().y - tg.size().y / 2.0),
            tg,
            FOAM,
        );
        if let Some(g) = ag {
            p.galley(
                Pos2::new(rect.min.x + about_x, rect.center().y - g.size().y / 2.0),
                g,
                MIST,
            );
        }
        let size = match (r.gone, r.size) {
            (true, _) => String::new(),
            (false, Some((b, true))) => format!("≥\u{a0}{}", amount(b)),
            (false, Some((b, false))) => amount(b),
            (false, None) if self.app_drive_pending(r) => "measuring…".into(),
            (false, None) => "not measured".into(),
        };
        if !size.is_empty() {
            size_text(p, rect, &size, if r.size.is_some() { FOAM } else { MIST });
        }
        a11y::row_summary(&resp, &[&r.app.name, &about, &size]);
        if let Some(tip) = tip {
            accessible_tooltip(&resp, &tip);
        }
        if let (Some(action_label), Some(g)) = (action, lg) {
            let enabled = ready && !busy && !cleaning;
            let color = if enabled { SHALLOWS } else { MIST };
            let lr = Rect::from_min_size(
                Pos2::new(
                    rect.max.x - ROW_RIGHT_RESERVE - g.size().x,
                    rect.center().y - g.size().y / 2.0,
                ),
                g.size(),
            );
            let hit = min_target_rect(lr, 4.0, rect);
            let desc = if enabled {
                None
            } else if cleaning_leftovers {
                Some("Available once leftover recycling finishes.")
            } else if cleaning {
                Some("Available once the cleaning that's running finishes.")
            } else if busy {
                Some("Available once the app being uninstalled is done.")
            } else {
                Some("Available once the scan finishes.")
            };
            let resp = link_in_rect(
                ui,
                hit,
                uninstall_link_id(k),
                action_label,
                &format!("{action_label} {}", r.app.name),
                13.0,
                color,
                enabled,
                desc,
            );
            if enabled {
                if resp.clicked() {
                    c.uninstall_ask = Some(k);
                }
            } else {
                accessible_tooltip(&resp, desc.unwrap());
            }
        }
    }

    /// Uninstalling, under the app's row: the question, the wait, and what
    /// it left with the offer to recycle it.
    fn uninstall_panel(&self, ui: &mut Ui, c: &mut Clicks) {
        let Some(job) = &self.uninstall else { return };
        let name = job.app.name.as_str();
        Frame::new().fill(ABYSS).inner_margin(Margin { left: 28, right: 40, top: 12, bottom: 14 }).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.0;
            let say = |ui: &mut Ui, t: &str| {
                let r = ui.add(egui::Label::new(RichText::new(t).size(15.0).color(FOAM)).wrap());
                a11y::live_status(&r, t);
            };
            match &job.stage {
                Stage::Ask => {
                    say(ui, &format!("Mopper starts the uninstaller that came with {name}, the same one Windows Settings runs. Follow its steps; it decides what to remove."));
                    small(ui, &format!("Once Windows no longer lists {name}, Mopper looks for what it left in AppData, ProgramData and Program Files, and asks before cleaning any of it."));
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let can_go = !matches!(self.clean_state, CleanState::Running { .. });
                        if button(ui, &format!("Uninstall {name}"), true, can_go) {
                            c.uninstall_go = true;
                        }
                        ui.add_space(12.0);
                        if button(ui, "Cancel", false, true) {
                            c.uninstall_close = true;
                        }
                    });
                }
                Stage::Starting(_) => {
                    say(ui, &format!("Starting the uninstaller for {name}…"));
                    small(ui, "If Windows asks for permission, answer there.");
                }
                Stage::Waiting { process, started, .. } => {
                    say(ui, &format!("Waiting for {name} to be uninstalled."));
                    small(ui, &format!("Follow its steps in its own window. Once Windows no longer lists {name}, Mopper looks for what it left."));
                    if process.is_none() {
                        small(ui, "Windows didn't tell Mopper which process started, so Mopper can't tell if you close it. Click Stop waiting if you cancelled or repaired it.");
                    } else if started.elapsed() >= WAIT_REMINDER {
                        small(ui, "Still waiting. If you cancelled, repaired, or already closed its window, click Stop waiting.");
                    }
                    ui.add_space(2.0);
                    if link(ui, "Stop waiting", 13.0) {
                        c.uninstall_stop = true;
                    }
                }
                Stage::StillListed { checked_again } => {
                    say(ui, &format!("The uninstaller for {name} closed, but Windows still lists it."));
                    if *checked_again {
                        small(ui, &format!("Checked just now — Windows still lists {name}. If its uninstaller is still open in another window, finish it there and click Check again."));
                    } else {
                        small(ui, "If you cancelled or repaired it, nothing more is needed. If it opened another window to finish uninstalling, click Check again once that window closes.");
                    }
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 16.0;
                        if link(ui, "Check again", 13.0) {
                            c.uninstall_check = true;
                        }
                        if link(ui, "Close", 13.0) {
                            c.uninstall_close = true;
                        }
                    });
                }
                Stage::Looking(_) => {
                    say(ui, &format!("Windows no longer lists {name}. Looking for what it left…"));
                }
                Stage::Found {
                    rows,
                    shared,
                    elsewhere,
                    stopped,
                } => self.found_panel(
                    ui,
                    FoundView {
                        name,
                        rows,
                        shared,
                        elsewhere: elsewhere.as_deref(),
                        stopped: *stopped,
                    },
                    c,
                ),
                Stage::Note { text, action } => {
                    say(ui, text);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        if let Some(act) = *action {
                            let show = match act {
                                RecoveryAction::ScanAgain => self.can_scan_again(),
                                RecoveryAction::RetryAdmin => self.can_retry(),
                                _ => true,
                            };
                            if show {
                                recovery_link(ui, act, 13.0, c);
                            }
                        }
                        if link(ui, "Close", 13.0) {
                            c.uninstall_close = true;
                        }
                    });
                }
            }
        });
    }

    fn found_panel(&self, ui: &mut Ui, view: FoundView<'_>, c: &mut Clicks) {
        let FoundView {
            name,
            rows,
            shared,
            elsewhere,
            stopped,
        } = view;
        let say = |ui: &mut Ui, t: &str| {
            let r = ui.add(egui::Label::new(RichText::new(t).size(15.0).color(FOAM)).wrap());
            a11y::live_status(&r, t);
        };
        let found: u64 = rows.iter().map(|&i| self.findings[i].bytes).sum();
        let waiting: Vec<usize> = rows
            .iter()
            .copied()
            .filter(|&i| self.outcome[i].is_none())
            .collect();
        let to_clean: Vec<usize> = waiting
            .iter()
            .copied()
            .filter(|&i| self.findings[i].cleanable())
            .collect();
        let running = matches!(self.clean_state, CleanState::Running { .. });
        let stopping = matches!(self.clean_state, CleanState::Running { stopping: true, .. });
        let mine_running = matches!(&self.clean_state, CleanState::Running { logs, .. } if logs.iter().any(|(i, _)| rows.contains(i)));
        if rows.is_empty() {
            say(ui, &format!("{name} is uninstalled. Mopper found nothing it left in AppData, ProgramData or Program Files."));
        } else if waiting.len() == rows.len() && !mine_running && !stopped {
            let folders = if rows.len() == 1 {
                "1 folder".to_string()
            } else {
                format!("{} folders", rows.len())
            };
            say(
                ui,
                &format!(
                    "{name} is uninstalled. It left {} in {folders}.",
                    amount(found)
                ),
            );
        } else if mine_running {
            let (d, r) = self.progress();
            ui.horizontal(|ui| {
                let msg = format!("Recycling what {name} left… {} so far.", amount(d + r));
                let resp =
                    ui.add(egui::Label::new(RichText::new(&msg).size(15.0).color(FOAM)).wrap());
                a11y::live_status_throttled(&resp, 1, &msg, 2.0);
                ui.add_space(12.0);
                let stop_label = if stopping { "Stopping" } else { "Stop" };
                if button(ui, stop_label, false, !stopping) {
                    c.clean = Some(CleanClick::Stop);
                }
            });
        } else {
            say(
                ui,
                &format!("{name} is uninstalled. {}", self.left_result(rows, stopped)),
            );
        }
        for &i in rows {
            let f = &self.findings[i];
            let mut line = format!("{} · ", f.paths[0].display());
            let needs_details = match &self.outcome[i] {
                None if stopped && !mine_running => {
                    line.push_str(&format!("not started · {}", amount(self.reclaimable(i))));
                    false
                }
                None => {
                    line.push_str(&amount(self.reclaimable(i)));
                    false
                }
                Some(Ok(r)) if r.stopped => {
                    let moved = r.recycled.bytes + r.deleted.bytes;
                    if moved == 0 {
                        line.push_str("stopped before anything was removed");
                    } else {
                        line.push_str(&format!("stopped partway · recycled {}", amount(moved)));
                        if r.left().1 > 0 {
                            line.push_str(&format!(", {} stayed", amount(r.left().1)));
                        }
                    }
                    r.left().1 > 0 || !r.problems.is_empty()
                }
                Some(Ok(r)) if r.recycled.bytes + r.deleted.bytes == 0 => {
                    line.push_str("nothing was removed: open it under App leftovers for why");
                    true
                }
                Some(Ok(r)) => {
                    line.push_str(&format!(
                        "recycled {}",
                        amount(r.recycled.bytes + r.deleted.bytes)
                    ));
                    if r.left().1 > 0 {
                        line.push_str(&format!(", {} stayed", amount(r.left().1)));
                    }
                    r.left().1 > 0 || !r.problems.is_empty()
                }
                Some(Err(_)) => {
                    line.push_str("not cleaned: open it under App leftovers for why");
                    true
                }
            };
            if let Some(label) = self.kept_label(i) {
                line.push_str(&format!(" · {label} kept, {}", amount(self.kept(i))));
            }
            if needs_details {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new("·").size(13.0).color(MIST));
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(RichText::new(&line).size(13.0).color(MIST));
                        recovery_link(ui, RecoveryAction::OpenFinding(i), 13.0, c);
                    });
                });
            } else {
                bullet(ui, &line);
            }
        }
        for (path, why) in shared {
            bullet(ui, &format!("Kept {}: {why}.", path.display()));
        }
        if let Some(dir) = elsewhere {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(RichText::new("·").size(13.0).color(MIST));
                ui.add(egui::Label::new(RichText::new(format!("Its install folder is still there, outside the folders Mopper cleans: {}.", dir.display())).size(13.0).color(MIST)).wrap());
            });
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                if link(ui, "Show in Explorer", 13.0) {
                    c.explorer = Some(dir.to_path_buf());
                }
            });
        }
        let recycled_any = rows
            .iter()
            .any(|&i| matches!(&self.outcome[i], Some(Ok(r)) if !r.recycled.is_empty()));
        if !to_clean.is_empty() && !mine_running {
            let total: u64 = to_clean.iter().map(|&i| self.reclaimable(i)).sum();
            let block = self.clean_blocker();
            let can = block.is_none();
            if stopped {
                let note = if to_clean.len() == 1 {
                    "1 folder wasn't started yet. You can recycle it now or leave it under App leftovers.".to_string()
                } else {
                    format!(
                        "{} folders weren't started yet. You can recycle them now or leave them under App leftovers.",
                        to_clean.len()
                    )
                };
                small(ui, &note);
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    if button(
                        ui,
                        &format!("Recycle remaining {}", amount(total)),
                        true,
                        can,
                    ) {
                        c.uninstall_clean = true;
                    }
                    if recycled_any {
                        recovery_link(ui, RecoveryAction::Tool(WinTool::RecycleBin), 13.0, c);
                    }
                    if link(ui, "Close", 13.0) {
                        c.uninstall_close = true;
                    }
                });
            } else {
                small(
                    ui,
                    if to_clean.len() == 1 {
                        "Send it to the Recycle Bin? You can restore it from there. Anything that looks like your own files stays where it is. It's also listed under App leftovers."
                    } else {
                        "Send them to the Recycle Bin? You can restore them from there. Anything that looks like your own files stays where it is. They're also listed under App leftovers."
                    },
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if button(ui, &format!("Recycle {}", amount(total)), true, can) {
                        c.uninstall_clean = true;
                    }
                    ui.add_space(12.0);
                    if button(ui, "Keep them", false, !running) {
                        c.uninstall_close = true;
                    }
                });
            }
            if let Some(why) = block {
                small(ui, why);
            }
        } else if !waiting.is_empty() && to_clean.is_empty() {
            small(ui, &format!("{LATER_SHORT}: they're listed under App leftovers, and Mopper leaves them where they are."));
            if link(ui, "Close", 13.0) {
                c.uninstall_close = true;
            }
        } else if !mine_running {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                if recycled_any {
                    recovery_link(ui, RecoveryAction::Tool(WinTool::RecycleBin), 13.0, c);
                }
                if link(ui, "Close", 13.0) {
                    c.uninstall_close = true;
                }
            });
        }
    }

    /// After recycling what an uninstalled app left: what went, what stayed.
    fn left_result(&self, rows: &[usize], stopped: bool) -> String {
        let (mut recycled, mut stayed, mut refused, mut any_stopped) =
            (0u64, 0u64, 0usize, stopped);
        for &i in rows {
            match &self.outcome[i] {
                Some(Ok(r)) => {
                    recycled += r.recycled.bytes + r.deleted.bytes;
                    stayed += r.left().1;
                    if r.stopped {
                        any_stopped = true;
                    }
                }
                Some(Err(_)) => refused += 1,
                None => {}
            }
        }
        let mut parts = vec![if any_stopped {
            if recycled > 0 {
                format!(
                    "Stopped partway. Moved {} to the Recycle Bin.",
                    amount(recycled)
                )
            } else {
                "Stopped before anything was recycled.".to_string()
            }
        } else {
            match (recycled, stayed, refused) {
                (0, 0, 0) => {
                    "Nothing was recycled: open the rows under App leftovers for why.".to_string()
                }
                (0, _, _) => "Nothing was recycled.".to_string(),
                (r, _, _) => format!("Moved {} to the Recycle Bin.", amount(r)),
            }
        }];
        if stayed > 0 {
            parts.push(format!(
                "{} stayed where it was: open the rows under App leftovers for why.",
                amount(stayed)
            ));
        }
        if refused > 0 {
            parts.push(if refused == 1 {
                "1 folder wasn't cleaned: open it under App leftovers for why.".to_string()
            } else {
                format!("{refused} folders weren't cleaned: open them under App leftovers for why.")
            });
        }
        parts.join(" ")
    }

    /// History, at the foot of the list: off with the offer to turn it on,
    /// or on with where it's kept and *Forget history* (decision 19).
    fn history_block(&self, ui: &mut Ui, c: &mut Clicks) {
        let indent = 16.0;
        let now = (self.clock)();
        let title = |ui: &mut Ui, t: &str| {
            ui.horizontal(|ui| {
                ui.add_space(indent);
                ui.label(RichText::new(t).size(13.0).family(semi()).color(FOAM));
            });
            ui.add_space(2.0);
        };
        let action = |ui: &mut Ui, t: &str| {
            let mut hit = false;
            ui.horizontal(|ui| {
                ui.add_space(indent);
                hit = link(ui, t, 13.0);
            });
            hit
        };
        match (&self.history.dir, &self.history.state) {
            (None, _) => {
                title(ui, "History · not available");
                small_wrapped(
                    ui,
                    "Windows didn't give Mopper a local app data folder to keep history in.",
                    indent,
                );
            }
            (Some(_), history::Loaded::Off) => {
                title(ui, "History · off");
                small_wrapped(
                    ui,
                    "Turn it on to see, when you scan again on another day, what grew since this scan. Mopper would keep only sizes, per app cache, standard folder and drive, never file or folder names, in one small file on this PC.",
                    indent,
                );
                ui.add_space(4.0);
                if action(ui, "Turn on history") {
                    c.history_on = true;
                }
            }
            (Some(dir), history::Loaded::On(h)) => {
                title(
                    ui,
                    &format!(
                        "History · on since {}",
                        history::date_text(h.since, now, self.cal)
                    ),
                );
                let on_drive: Vec<&history::Change> = self
                    .history
                    .changes
                    .iter()
                    .filter(|c| c.drive == self.drive_sel)
                    .collect();
                let status = if self.scan_stopped && !self.history.recorded_once {
                    "Stopped scans aren't added to history. Run a full scan to record this one."
                        .to_string()
                } else if !self.history.recorded_once {
                    "Mopper adds this scan once it finishes.".to_string()
                } else if on_drive.is_empty() {
                    "Mopper compares from your next scan on another day.".to_string()
                } else if self.grew_rows().is_empty() {
                    let first = on_drive.iter().map(|c| c.since).min().unwrap_or(now);
                    format!(
                        "Nothing here grew by {} or more since {}.",
                        amount(history::WORTH_SAYING),
                        history::date_text(first, now, self.cal)
                    )
                } else {
                    "What grew is at the top of this list.".to_string()
                };
                small_wrapped(
                    ui,
                    &format!("{status} Kept only on this PC, in {}.", dir.display()),
                    indent,
                );
                if let Some(note) = self.coverage_note() {
                    ui.add_space(4.0);
                    small_wrapped(ui, &note, indent);
                    if self.can_retry() {
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            ui.add_space(indent);
                            if link(ui, "Retry as administrator", 12.0) {
                                c.retry = true;
                            }
                        });
                    }
                }
                ui.add_space(4.0);
                if action(ui, "Forget history") {
                    c.history_forget = true;
                }
            }
            (Some(_), history::Loaded::Unreadable(why)) => {
                title(ui, "History · can't be read");
                small_wrapped(ui, &format!("Mopper found a history file it can't use: {why}. The file was left as it is."), indent);
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.add_space(indent);
                    ui.spacing_mut().item_spacing.x = 16.0;
                    if link(ui, "Open folder", 13.0) {
                        c.history_open_folder = true;
                    }
                    if link(ui, "Try again", 13.0) {
                        c.history_retry = true;
                    }
                    if link(ui, "Forget history", 13.0) {
                        c.history_forget = true;
                    }
                });
            }
        }
        if let Some(err) = &self.history.save_error {
            ui.add_space(4.0);
            small_wrapped(ui, err, indent);
        }
        if let Some(n) = &self.history.note {
            ui.add_space(4.0);
            small_wrapped(ui, n, indent);
        }
    }

    fn managed_block(&self, ui: &mut Ui, items: &[Managed], c: &mut Clicks) {
        let measured: u64 = items.iter().filter_map(|m| m.bytes).sum();
        let letter = self
            .drives
            .get(self.drive_sel)
            .map(|d| d.letter())
            .unwrap_or_default();
        let title = format!("Windows-managed storage on {letter}");
        let names: Vec<&str> = items.iter().map(|m| m.name).collect();
        let preview = if names.len() > 3 {
            format!(
                "{}, {}, {} and {} more · not part of this cleanup",
                names[0],
                names[1],
                names[2].to_lowercase(),
                names.len() - 3
            )
        } else {
            format!("{} · not part of this cleanup", names.join(", "))
        };
        let total = amount(measured);
        let a11y_label = format!("{title}, {total}");
        let header = CardHeader {
            title: &title,
            muted: " · measured",
            sub: &preview,
            size: Some(&total),
            a11y_label: &a11y_label,
        };
        if collapsible_card(ui, self.motion(), self.managed_open, &header, |ui| {
            for m in items {
                hline(ui);
                let (label, act) = match m.action {
                    ManagedAction::Tool(t) => (t.label(), m.action),
                    ManagedAction::Directions { .. } => ("How to turn off", m.action),
                };
                let width = ui.available_width();
                let lg = ui.painter().layout_no_wrap(
                    label.into(),
                    FontId::proportional(13.0),
                    Color32::PLACEHOLDER,
                );
                let cons_w = row_mid_width(width, 200.0, lg.size().x + 16.0).max(ROW_MID_MIN_W);
                let cg = wrap_mist(ui, m.consequence.into(), cons_w);
                let (rect, resp) = ui.allocate_exact_size(
                    Vec2::new(width, (cg.size().y + 20.0).max(48.0)),
                    Sense::hover(),
                );
                let p = ui.painter();
                p.text(
                    Pos2::new(rect.min.x + 28.0, rect.center().y),
                    Align2::LEFT_CENTER,
                    m.name,
                    FontId::proportional(15.0),
                    FOAM,
                );
                let lr = Rect::from_min_size(
                    Pos2::new(
                        rect.max.x - ROW_RIGHT_RESERVE - lg.size().x,
                        rect.center().y - lg.size().y / 2.0,
                    ),
                    lg.size(),
                );
                let hit = min_target_rect(lr, 4.0, rect);
                p.galley(
                    Pos2::new(rect.min.x + 200.0, rect.center().y - cg.size().y / 2.0),
                    cg,
                    MIST,
                );
                let size = m.bytes.map(amount).unwrap_or_else(|| "not measured".into());
                size_text(p, rect, &size, if m.bytes.is_some() { FOAM } else { MIST });
                a11y::row_summary(&resp, &[m.name, m.consequence, &size]);
                let r = link_in_rect(
                    ui,
                    hit,
                    ui.scope_id().with(("act", m.name)),
                    label,
                    &format!("{label}, {}", m.name),
                    13.0,
                    SHALLOWS,
                    true,
                    None,
                );
                if r.clicked() {
                    match act {
                        ManagedAction::Tool(t) => c.tool = Some(t),
                        ManagedAction::Directions { text, .. } => c.directions = Some(text),
                    }
                }
                if let ManagedAction::Directions { text, command } = m.action {
                    if self.directions == Some(text) {
                        let key = format!("cmd:{command}");
                        let copied = self.is_copied(&key);
                        let copy_label = if copied { "Copied" } else { "Copy command" };
                        let copy_color = if copied { SAFE } else { SHALLOWS };
                        ui.horizontal(|ui| {
                            ui.add_space(28.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.add(
                                    egui::Label::new(RichText::new(text).size(13.0).color(FOAM))
                                        .selectable(true),
                                );
                                if link_color(ui, copy_label, 13.0, copy_color) {
                                    c.copy = Some((key, command.to_string()));
                                }
                            });
                        });
                        ui.add_space(8.0);
                    }
                }
            }
        }) {
            c.managed = true;
        }
    }

    fn group(&self, ui: &mut Ui, g: Group, c: &mut Clicks, narrow: bool) {
        let mut has_items = false;
        let mut total = 0u64;
        let mut rec_total = 0usize;
        let mut rec_on = 0usize;
        for i in self.on_drive_iter(g) {
            has_items = true;
            total += self.reclaimable(i);
            if g == Group::CachesTemp
                && self.findings[i].default_selected()
                && self.is_row_selectable(i)
            {
                rec_total += 1;
                if self.checked[i] {
                    rec_on += 1;
                }
            }
        }
        let (name, sub, stripe) = match g {
            Group::CachesTemp => (
                "Caches & temporary files",
                "Verified caches are selected. The group box ticks verified items only.",
                SAFE,
            ),
            Group::Leftovers => (
                "App leftovers",
                if self.apps_loaded {
                    "Review before recycling. These start unchecked."
                } else {
                    "Waiting for the installed-app list."
                },
                CAUTION,
            ),
        };
        // Header
        let (rect, hdr_resp) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 56.0), Sense::hover());
        let p = ui.painter();
        p.rect_filled(
            Rect::from_min_size(rect.min, Vec2::new(4.0, rect.height())),
            0.0,
            stripe,
        );
        if g == Group::CachesTemp {
            let state = if rec_on == 0 {
                0
            } else if rec_on == rec_total {
                2
            } else {
                1
            };
            let b = Rect::from_center_size(
                Pos2::new(rect.min.x + 29.0, rect.center().y),
                Vec2::splat(18.0),
            );
            let r = check_box(
                ui,
                b,
                ui.scope_id().with(("gbox", g as usize)),
                state,
                rec_total > 0,
                "Select verified caches & temporary files",
            );
            if r.clicked() && rec_total > 0 {
                c.group_box = Some(g);
            }
        }
        let p = ui.painter();
        p.text(
            Pos2::new(rect.min.x + 50.0, rect.min.y + 18.0),
            Align2::LEFT_CENTER,
            name,
            FontId::new(15.0, semi()),
            FOAM,
        );
        let w = rect.width() - 50.0 - SIZE_COL - 52.0;
        p.galley(
            Pos2::new(rect.min.x + 50.0, rect.min.y + 30.0),
            trunc(p, sub, 13.0, MIST, w, false),
            MIST,
        );
        let total_text = has_items.then(|| amount(total));
        if let Some(t) = &total_text {
            size_text(p, rect, t, FOAM);
        }
        let hdr_label = match &total_text {
            Some(t) => format!("{name}, {sub}, {t}"),
            None => format!("{name}, {sub}"),
        };
        a11y::heading(&hdr_resp, &hdr_label);

        if !has_items {
            hline(ui);
            let msg: String = match self
                .drives
                .get(self.drive_sel)
                .map(|d| (d.letter(), &d.status))
            {
                Some((letter, DriveStatus::NotScanned)) => {
                    format!("Scan {letter} to check this drive.")
                }
                Some((letter, DriveStatus::Queued | DriveStatus::Scanning(_))) => {
                    format!("Scanning {letter}…")
                }
                Some((letter, DriveStatus::Failed(_))) => format!("Couldn't read {letter}."),
                Some((letter, DriveStatus::Stopped)) => {
                    format!("Scan stopped before finishing {letter}.")
                }
                _ => match g {
                    Group::CachesTemp if !self.auto_done && !self.scan_stopped => "Looking…".into(),
                    Group::Leftovers if !self.apps_loaded && !self.scan_stopped => {
                        "Checked after caches, once the installed-app list is read.".into()
                    }
                    _ if self.scan_stopped => {
                        "Scan stopped before finishing. Run Scan again for a complete check.".into()
                    }
                    _ => "Nothing found here.".into(),
                },
            };
            note_row(ui, &msg);
            return;
        }
        let more = self.show_more[g as usize];
        let mut hidden = (0usize, 0u64, 0u64);
        for i in self.on_drive_iter(g) {
            let f = &self.findings[i];
            // Sized as first measured, so cleaning never moves a row (decision 12).
            let first_size = match &self.outcome[i] {
                Some(Ok(r)) => r.measured,
                _ => f.reclaimable(),
            };
            if !more && first_size < SMALL_ROW {
                hidden.0 += 1;
                hidden.1 += self.reclaimable(i);
                if self.checked[i] && self.is_row_selectable(i) {
                    hidden.2 += self.reclaimable(i);
                }
                continue;
            }
            hline(ui);
            self.row(ui, i, c, narrow);
        }
        if hidden.0 > 0 || more {
            hline(ui);
            let text = if more {
                "Show fewer".to_string()
            } else if g == Group::CachesTemp {
                format!(
                    "Show {} more · {} of {} selected",
                    hidden.0,
                    amount(hidden.2),
                    amount(hidden.1)
                )
            } else {
                format!("Show {} more · {}", hidden.0, amount(hidden.1))
            };
            ui.horizontal(|ui| {
                ui.set_height(36.0);
                ui.add_space(50.0);
                if link(ui, &text, 13.0) {
                    c.show_more = Some(g);
                }
            });
        }
        if g == Group::CachesTemp && !self.auto_done && !self.scan_stopped {
            hline(ui);
            note_row(ui, "Still looking…");
        }
    }

    fn row(&self, ui: &mut Ui, i: usize, c: &mut Clicks, narrow: bool) {
        let f = &self.findings[i];
        let open = self.open_row == Some(i);
        let line = row_line(f, self.outcome[i].as_ref(), self.kept_label(i).as_deref());
        // A lower bound when part of it couldn't be read (decision 20).
        let size = if f.unreadable > 0 {
            format!("≥\u{a0}{}", amount(self.reclaimable(i)))
        } else {
            amount(self.reclaimable(i))
        };
        let m = self.motion();
        let disc_id = Id::unique(("row_disc", i));
        let chev_t = motion::animate_bool(ui.ctx(), disc_id.with("chev"), open, m.chevron());
        match finding_row(
            ui,
            i,
            &f.title,
            &line,
            &size,
            self.is_row_selectable(i),
            self.checked[i],
            open,
            narrow,
            self.scroll_to_row == Some(i),
            chev_t,
        ) {
            FindingRowAction::ToggleCheck => c.toggle_check = Some(i),
            FindingRowAction::ToggleOpen => c.toggle_open = Some(i),
            FindingRowAction::None => {}
        }
        reveal(ui, disc_id, open, m.disclosure(), |ui| {
            self.opened(ui, i, c);
        });
    }

    /// The opened row: consequence, evidence, kept data and a receipt whose
    /// amounts end on the size column's edge.
    fn opened(&self, ui: &mut Ui, i: usize, c: &mut Clicks) {
        let f = &self.findings[i];
        let kept = self.kept(i);
        let included: u64 = f.personal.iter().map(|p| p.bytes).sum::<u64>() - kept;
        Frame::new().fill(CURRENT).inner_margin(Margin { left: 50, right: 40, top: 4, bottom: 16 }).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let left_w = ui.available_width() - 220.0;
                ui.vertical(|ui| {
                    ui.set_width(left_w);
                    ui.spacing_mut().item_spacing.y = 4.0;
                    if f.confidence == Confidence::Possible {
                        let badge = if f.group == Group::Leftovers { "Possible leftover" } else { "Not verified" };
                        Frame::new().stroke(Stroke::new(1.0, CAUTION)).corner_radius(10.0).inner_margin(Margin::symmetric(8, 1)).show(ui, |ui| {
                            ui.label(RichText::new(badge).size(12.0).color(CAUTION));
                        });
                        ui.add_space(4.0);
                    }
                    ui.add(egui::Label::new(RichText::new(opened_sentence(f, kept, self.kept_label(i).as_deref())).size(15.0).color(FOAM)).wrap());
                    ui.add_space(8.0);
                    ui.label(RichText::new("Why Mopper thinks this").size(12.0).color(MIST));
                    for e in &f.evidence {
                        bullet(ui, e);
                    }
                    if f.newest == 0 {
                        bullet(ui, &format!("{}.", files_text(f.files)));
                    } else {
                        bullet(ui, &format!("{}. Newest file Mopper found was changed {}.", files_text(f.files), fmt_age(f.newest)));
                    }
                    if !f.inside.is_empty() {
                        let parts: Vec<String> = f.inside.iter().take(3).map(|(n, b)| format!("{n} {}", amount(*b))).collect();
                        bullet(ui, &format!("Largest inside: {}.", parts.join(", ")));
                    }
                    if f.rebuilt {
                        bullet(ui, "The app or Windows recreates this when it's needed.");
                    }
                    if let Some(h) = self.history_line(i) {
                        bullet(ui, &h);
                    }
                    for (idx, path) in f.paths.iter().take(3).enumerate() {
                        let text = path.display().to_string();
                        let key = format!("path:{i}:{idx}");
                        if path_copy_row(ui, &text, self.is_copied(&key)) {
                            c.copy = Some((key, text));
                        }
                    }
                    if f.paths.len() > 3 {
                        bullet(ui, &format!("and {} more folders", f.paths.len() - 3));
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.set_min_height(MIN_TARGET);
                        if !f.personal.is_empty() {
                            let verb = if self.open_kept { "hide" } else { "show" };
                            let summary = match (kept, included) {
                                (k, 0) => format!("{} kept · {}", self.kept_label(i).unwrap_or_else(|| "Personal data".into()), amount(k)),
                                (0, n) => format!("Personal data included · {}", amount(n)),
                                (k, n) => format!("Personal data · {} kept, {} included", amount(k), amount(n)),
                            };
                            if link_color(ui, &format!("{summary} · {verb}"), 13.0, FOAM) {
                                c.kept = true;
                            }
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if link(ui, "Show in Explorer", 13.0) {
                                c.explorer = Some(f.paths[0].clone());
                            }
                        });
                    });
                    if self.open_kept && !f.personal.is_empty() {
                        let why = if f.cleanable() {
                            "This may be your only copy. Mopper leaves it in place unless you include it here; then it goes to the Recycle Bin with the rest."
                        } else {
                            "This may be your only copy. Mopper leaves it in place."
                        };
                        ui.add(egui::Label::new(RichText::new(why).size(12.0).color(MIST)).wrap());
                        for (k, pd) in f.personal.iter().enumerate() {
                            let inc = self.include_personal.contains(&(i, k));
                            ui.horizontal(|ui| {
                                ui.set_min_height(MIN_TARGET);
                                let state = if inc { "to the Recycle Bin" } else { "kept" };
                                ui.label(RichText::new(format!("{} · {} · {state}", pd.label, amount(pd.bytes))).size(12.0).color(if inc { CAUTION } else { FOAM }));
                                if f.cleanable() && self.outcome[i].is_none() && link(ui, if inc { "Keep it" } else { "Include it" }, 12.0) {
                                    c.personal = Some((i, k));
                                }
                                if link(ui, "Show", 12.0) {
                                    c.explorer = Some(pd.path.clone());
                                }
                            });
                        }
                    }
                });
                ui.add_space(20.0);
                ui.vertical(|ui| {
                    ui.set_width(200.0);
                    match &self.outcome[i] {
                        Some(o) => {
                            let can_retry = matches!(self.clean_state, CleanState::Idle) && self.retry.is_none();
                            what_happened(ui, i, o, &self.drives.get(self.finding_drive_of(i)).map(|d| d.letter()).unwrap_or_default(), can_retry, self.can_scan_again(), c);
                        }
                        None => receipt(ui, f, self.reclaimable(i), kept, self.can_retry() && f.hold().is_some() && !f.denied.is_empty(), c),
                    }
                });
            });
        });
    }
}

// ------------------------------------------------------------- copy --

/// Why a ticked row isn't cleaned by this build (decisions 24 and 25).
const LATER_BUILD: &str = if crate::rules::DECISION_25 {
    "Mopper doesn't clean some of what's ticked yet. Open those rows for why."
} else {
    "This build cleans only File Explorer's thumbnail and icon cache. Cleaning other items comes in a later build."
};
const LATER_SHORT: &str = if crate::rules::DECISION_25 {
    "Some of this isn't cleaned yet"
} else {
    "This build cleans only the thumbnail cache"
};

/// The one-line consequence on a closed row. Must stay short (decision 8).
fn row_line(
    f: &Finding,
    outcome: Option<&Result<Receipt, CleanError>>,
    kept_label: Option<&str>,
) -> String {
    match outcome {
        Some(Ok(r)) => return cleaned_line(r),
        Some(Err(CleanError::Refused(clean::Refused::AppRunning { app, .. }))) => {
            return format!("Not cleaned: {app} is running. Open to try again.");
        }
        Some(Err(CleanError::Refused(clean::Refused::RunningInside(exe)))) => {
            return format!("Not cleaned: {exe} is running from this folder. Open to try again.");
        }
        Some(Err(_)) => return "Not cleaned. Open for why.".into(),
        None => {}
    }
    if let Some(why) = f.hold() {
        return first_sentence(why);
    }
    if f.group == Group::Leftovers {
        return match (&f.left_by, kept_label) {
            (Some(a), Some(l)) => format!("Left by {a}, which you uninstalled. {l} is kept."),
            (Some(a), None) => format!("Left by {a}, which you uninstalled."),
            (None, Some(l)) => format!("No installed app matched. {l} is kept."),
            (None, None) => "No installed app matched this folder.".into(),
        };
    }
    first_sentence(&f.consequence)
}

/// A cleaned row's line: what happened, then what was left.
fn cleaned_line(r: &Receipt) -> String {
    let (d, rc) = (r.deleted.bytes, r.recycled.bytes);
    let what = match (d, rc) {
        (0, 0) if r.deleted.is_empty() && r.recycled.is_empty() => {
            "nothing was removed".to_string()
        }
        (_, 0) if r.recycled.is_empty() => format!("{} deleted", amount(d)),
        (0, _) if r.deleted.is_empty() => format!("{} moved to the Recycle Bin", amount(rc)),
        _ => format!("{} deleted, {} recycled", amount(d), amount(rc)),
    };
    if r.stopped {
        return format!("Stopped partway: {what}. Open for why.");
    }
    let (left, left_bytes) = r.left();
    if left > 0 {
        format!(
            "Cleaned: {what}. {} was left; open for why.",
            amount(left_bytes)
        )
    } else if d + rc == 0 && !r.problems.is_empty() {
        format!("Cleaned: {what}. Open for why.")
    } else {
        format!("Cleaned: {what}.")
    }
}

fn first_sentence(text: &str) -> String {
    let first = text
        .split(". ")
        .next()
        .unwrap_or(text)
        .trim_end_matches('.');
    format!("{first}.")
}

/// The opened row's lead sentence: what was observed, then what could happen.
fn opened_sentence(f: &Finding, kept: u64, kept_label: Option<&str>) -> String {
    match f.group {
        Group::CachesTemp => f.consequence.clone(),
        Group::Leftovers => {
            let mut s = match &f.left_by {
                Some(a) => format!("{a} left this when you uninstalled it with Mopper. If you install {a} again, it starts afresh; you can restore this from the Recycle Bin."),
                None => String::from("No installed app matched this folder. Recycling it could reset an app that still uses it; you can restore it from the Recycle Bin."),
            };
            if let (true, Some(l)) = (kept > 0, kept_label) {
                s.push_str(&format!(
                    " Mopper keeps the {} of {}.",
                    amount(kept),
                    l.to_lowercase()
                ));
            }
            s
        }
    }
}

// ------------------------------------------------------------ painting --

/// `retry`: *Retry as administrator* can measure what this row couldn't read.
fn receipt(ui: &mut Ui, f: &Finding, reclaimable: u64, kept: u64, retry: bool, c: &mut Clicks) {
    let (now, rec) = match f.action {
        Action::DeleteNow => (reclaimable, 0),
        Action::Recycle => (0, reclaimable),
    };
    ui.label(
        RichText::new(if f.selectable() {
            "If you clean it"
        } else {
            "What's here"
        })
        .size(12.0)
        .color(MIST),
    );
    ui.add_space(4.0);
    if f.selectable() {
        // Permanent deletion is named before the click, not after (decision 24).
        for (k, v) in [
            ("Deleted for good", now),
            ("To the Recycle Bin", rec),
            ("Kept", kept),
        ] {
            receipt_line(ui, k, &amount(v), false);
        }
        receipt_rule(ui);
    }
    let total = if f.unreadable > 0 {
        format!("≥\u{a0}{}", amount(f.bytes))
    } else {
        amount(f.bytes)
    };
    receipt_line(ui, "Total", &total, true);
    ui.add_space(6.0);
    if f.unreadable > 0 {
        let lower_bound = format!(
            "At least this much: Windows didn't let Mopper read {} inside, so they aren't counted{}.",
            plural(f.unreadable as u64, "folder", "folders"),
            if f.cleanable() { " and won't be cleaned" } else { "" }
        );
        ui.add(egui::Label::new(RichText::new(lower_bound).size(12.0).color(MIST)).wrap());
        ui.add_space(4.0);
        if retry {
            recovery_link(ui, RecoveryAction::RetryAdmin, 12.0, c);
            ui.add_space(4.0);
        }
    }
    let mut notes: Vec<String> = Vec::new();
    let rule = f.rule.and_then(crate::rules::by_id);
    if f.cleanable() {
        notes.push(match f.action {
            Action::DeleteNow => {
                "Tick it and use the button below. Only what's shown here is deleted.".into()
            }
            Action::Recycle => {
                "Tick it and use the button below. You can restore it from the Recycle Bin.".into()
            }
        });
        if let Some(r) = rule {
            let close_app = if !r.close_first.is_empty() {
                Some(r.app)
            } else if r.id == "chromium" && !crate::rules::chromium_exes(&f.app).is_empty() {
                Some(f.app.as_str())
            } else {
                None
            };
            if let Some(app) = close_app {
                notes.push(format!(
                    "Close {app} first: Mopper won't clean this while it's running."
                ));
            }
        }
    } else if let Some(h) = f.hold() {
        notes.push(h.into());
    } else {
        notes.push("Cleaning this comes in a later build.".into());
    }
    for n in notes {
        ui.add(egui::Label::new(RichText::new(n).size(12.0).color(MIST)).wrap());
        ui.add_space(4.0);
    }
    if rule.is_some_and(|r| r.hold == crate::rules::ADMIN_ONLY) {
        recovery_link(ui, RecoveryAction::Tool(WinTool::StorageSettings), 12.0, c);
    }
}

/// The receipt after cleaning: what actually happened, next to what the
/// scan measured.
fn what_happened(
    ui: &mut Ui,
    i: usize,
    o: &Result<Receipt, CleanError>,
    letter: &str,
    can_retry: bool,
    can_scan_again: bool,
    c: &mut Clicks,
) {
    let live_id = ui.scope_id().with(("what-happened-live", i));
    let r = match o {
        Ok(r) => r,
        Err(why) => {
            let title_r = ui.label(
                RichText::new("Nothing was cleaned")
                    .size(12.0)
                    .color(CAUTION),
            );
            ui.add_space(4.0);
            let why_text = why.text();
            let body_r =
                ui.add(egui::Label::new(RichText::new(&*why_text).size(12.0).color(FOAM)).wrap());
            let alert_text = format!("Nothing was cleaned. {why_text}");
            let alert_resp = ui.interact(title_r.rect.union(body_r.rect), live_id, Sense::hover());
            a11y::live_alert(&alert_resp, &alert_text);
            if why.can_retry_inline() {
                ui.add_space(8.0);
                if button(ui, "Try again", true, can_retry) {
                    c.retry_clean = Some(i);
                }
            }
            return;
        }
    };
    if r.stopped {
        let heading_r = ui.label(
            RichText::new("Cleaning stopped partway")
                .size(12.0)
                .color(CAUTION),
        );
        let alert_resp = ui.interact(heading_r.rect, live_id, Sense::hover());
        a11y::live_alert(&alert_resp, "Cleaning stopped partway");
    } else {
        // A plain heading: a live region here would only announce "What
        // happened" once per open receipt, on top of the dock's own result.
        ui.label(RichText::new("What happened").size(12.0).color(MIST));
    }
    ui.add_space(4.0);
    if !r.deleted.is_empty() || r.recycled.is_empty() {
        receipt_line(
            ui,
            &format!("Deleted · {}", files_text(r.deleted.files)),
            &amount(r.deleted.bytes),
            true,
        );
    }
    if !r.recycled.is_empty() {
        receipt_line(
            ui,
            &format!("Recycled · {}", files_text(r.recycled.files)),
            &amount(r.recycled.bytes),
            true,
        );
    }
    if !r.kept.is_empty() {
        receipt_line(ui, "Kept", &amount(r.kept.bytes), false);
    }
    // After a stop, what was left is unknown, so no "left" line is shown.
    if !r.stopped {
        receipt_line(
            ui,
            &format!("Left, in use · {}", r.in_use.count),
            &amount(r.in_use.bytes),
            false,
        );
        for (label, t) in [
            ("Left, Windows refused · ", &r.denied),
            ("Left, changed since the scan · ", &r.changed),
            ("Left, the Bin can't take it · ", &r.no_bin),
        ] {
            if !t.is_empty() {
                receipt_line(ui, &format!("{label}{}", t.count), &amount(t.bytes), false);
            }
        }
    }
    receipt_rule(ui);
    receipt_line(ui, "The scan measured", &amount(r.measured), false);
    if let Some(g) = r.free_gained() {
        let v = if g >= 0 {
            format!("+{}", amount(g as u64))
        } else {
            format!("−{}", amount(g.unsigned_abs()))
        };
        receipt_line(ui, &format!("{letter} free space"), &v, false);
    }
    ui.add_space(6.0);
    let mut notes: Vec<String> = Vec::new();
    if !r.recycled.is_empty() {
        notes.push("Recycled files still take up space until the Recycle Bin is emptied. Until then you can restore them from there.".into());
    }
    if !r.in_use.is_empty() {
        notes.push("Another program had some of these open, so they were left. They usually free up after a restart; then scan and clean again.".into());
    }
    if !r.denied.is_empty() {
        notes.push("Windows refused some of these. They may still be in use, protected by permissions, or already being deleted; Mopper can't tell which and doesn't change permissions.".into());
    }
    if !r.changed.is_empty() {
        notes.push("Some files were new, bigger, or no longer plain files when Mopper checked them, so they were left: Mopper never cleans more than it showed you. Scan again to include them.".into());
    }
    if !r.no_bin.is_empty() {
        notes.push("Windows can't put some of these in the Recycle Bin: they're bigger than the Bin allows, or the Bin is turned off for this drive. Mopper left them rather than delete them for good.".into());
    }
    if r.free_gained()
        .is_some_and(|g| (g - r.deleted.bytes as i64).unsigned_abs() > 64 * 1024 * 1024)
    {
        notes.push("Free space changed by a different amount than Mopper deleted, usually because other programs were writing to the drive at the same time.".into());
    }
    notes.extend(r.problems.iter().take(3).cloned());
    if r.problems.len() > 3 {
        notes.push(format!("…and {} more like these.", r.problems.len() - 3));
    }
    for n in notes {
        ui.add(egui::Label::new(RichText::new(n).size(12.0).color(MIST)).wrap());
        ui.add_space(4.0);
    }
    let mut actions = Vec::new();
    if !r.recycled.is_empty() {
        actions.push(RecoveryAction::Tool(WinTool::RecycleBin));
    }
    if can_scan_again && (!r.in_use.is_empty() || !r.changed.is_empty() || r.stopped) {
        actions.push(RecoveryAction::ScanAgain);
    }
    recovery_links(ui, &actions, 12.0, c);
}

fn files_text(n: u64) -> String {
    plural(n, "file", "files")
}

fn plural(n: u64, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", fmt_count(n))
    }
}

/// The dock's two lines after cleaning: what happened first (decision 8).
/// The second line is parts in order of importance, joined while they fit.
fn result_lines(l: &Cleaned, letter: &str, free: u64) -> (String, Vec<String>) {
    let head = match (l.deleted, l.recycled) {
        _ if l.stopped => "Cleaning stopped partway".to_string(),
        (0, 0) => "Nothing was cleaned".to_string(),
        (d, 0) => format!("Freed {} on {letter}", amount(d)),
        (0, r) => format!("Moved {} to the Recycle Bin", amount(r)),
        (d, r) => format!("Freed {} · recycled {} on {letter}", amount(d), amount(r)),
    };
    let mut parts = Vec::new();
    if l.stopped {
        let mut done = Vec::new();
        if l.deleted > 0 {
            done.push(format!("deleted {}", amount(l.deleted)));
        }
        if l.recycled > 0 {
            done.push(format!("recycled {}", amount(l.recycled)));
        }
        let done = if done.is_empty() {
            "nothing logged".to_string()
        } else {
            done.join(", ")
        };
        parts.push(format!("Before it stopped: {done}"));
        parts.push("Scan again to see what's left".into());
        return (head, parts);
    }
    if l.refused > 0 {
        parts.push(if l.refused == 1 {
            "1 item wasn't cleaned: open it for why".to_string()
        } else {
            format!("{} items weren't cleaned: open them for why", l.refused)
        });
    }
    if l.left > 0 {
        parts.push(if l.left == 1 {
            "1 file was left".to_string()
        } else {
            format!("{} files were left", fmt_count(l.left))
        });
    }
    parts.push(format!("{letter} now has {} free", amount(free)));
    if l.recycled > 0 {
        parts.push("empty the Bin to free the rest".into());
    }
    if l.problems > 0 && l.left == 0 {
        parts.push("open the rows for details".into());
    }
    (head, parts)
}

/// Joins `parts` with " · " while they fit in `max_w`. Even the first part
/// must fit within `max_w`; parts are dropped whole, never cut.
fn fit_parts(
    p: &egui::Painter,
    parts: &[String],
    size: f32,
    color: Color32,
    max_w: f32,
) -> Option<Arc<egui::Galley>> {
    let mut text = parts.first()?.clone();
    let mut best = p.layout_no_wrap(text.clone(), FontId::proportional(size), color);
    if best.size().x > max_w {
        return None;
    }
    for part in &parts[1..] {
        let longer = format!("{text} · {part}");
        let g = p.layout_no_wrap(longer.clone(), FontId::proportional(size), color);
        if g.size().x > max_w {
            break;
        }
        text = longer;
        best = g;
    }
    Some(best)
}

// A confirmation must always say what cannot be undone, even when
// lower-priority status text would normally be omitted for lack of room.
fn dock_detail(
    p: &egui::Painter,
    parts: &[String],
    color: Color32,
    room: f32,
    confirm: bool,
) -> Option<Arc<egui::Galley>> {
    fit_parts(p, parts, 13.0, color, room).or_else(|| {
        let warning = parts.first().filter(|_| confirm)?;
        Some(p.layout_no_wrap(warning.clone(), FontId::proportional(13.0), color))
    })
}

fn fit_parts_tabular(
    p: &egui::Painter,
    parts: &[String],
    size: f32,
    color: Color32,
    max_w: f32,
) -> Option<Arc<egui::Galley>> {
    let font = FontId::proportional(size);
    let mut text = parts.first()?.clone();
    let mut best = layout_tabular(p, &text, font.clone(), color);
    if best.size().x > max_w {
        return None;
    }
    for part in &parts[1..] {
        let longer = format!("{text} · {part}");
        let g = layout_tabular(p, &longer, font.clone(), color);
        if g.size().x > max_w {
            break;
        }
        text = longer;
        best = g;
    }
    Some(best)
}

/// Picks the first candidate in `options` whose single-line width fits in
/// `max_w`, falling back to the last (most compact) candidate so amounts are
/// never elided.
fn fit_candidate(
    p: &egui::Painter,
    options: &[String],
    font: FontId,
    color: Color32,
    max_w: f32,
) -> Arc<egui::Galley> {
    let mut last = None;
    for opt in options {
        let g = p.layout_no_wrap(opt.clone(), font.clone(), color);
        if g.size().x <= max_w {
            return g;
        }
        last = Some(g);
    }
    last.unwrap_or_else(|| p.layout_no_wrap(String::new(), font, color))
}

/// Tests only: the dock's lines after the cleaner stopped partway, having
/// logged `log`.
#[cfg(test)]
pub(crate) fn dock_after_stop(log: &clean::Log) -> (String, Vec<String>) {
    let l = Cleaned {
        deleted: log.deleted.bytes,
        recycled: log.recycled.bytes,
        stopped: true,
        ..Default::default()
    };
    result_lines(&l, "C:", 0)
}

fn receipt_rule(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 7.0), Sense::hover());
    ui.painter().line_segment(
        [
            Pos2::new(r.min.x, r.center().y),
            Pos2::new(r.max.x, r.center().y),
        ],
        Stroke::new(1.0, SHORE),
    );
}

fn receipt_line(ui: &mut Ui, k: &str, v: &str, strong: bool) {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 22.0), Sense::hover());
    let p = ui.painter();
    p.text(
        Pos2::new(r.min.x, r.center().y),
        Align2::LEFT_CENTER,
        k,
        FontId::proportional(13.0),
        MIST,
    );
    let font = if strong {
        FontId::new(13.0, semi())
    } else {
        FontId::proportional(13.0)
    };
    paint_tabular(
        p,
        Pos2::new(r.max.x, r.center().y),
        Align2::RIGHT_CENTER,
        v,
        font,
        FOAM,
    );
    a11y::static_text(&resp, &format!("{k}: {v}"));
}

fn tabular_digit_widths_key(font: &FontId, pixels_per_point: f32) -> Id {
    Id::unique((
        "tabular_digit_widths",
        &font.family,
        font.size.to_bits(),
        pixels_per_point.to_bits(),
    ))
}

/// Measures and caches the unrounded advance widths of ASCII digits `0`–`9`
/// plus the widest digit (`cell_w`) per `(font, pixels_per_point)` in the
/// `egui::Context` temporary store.
fn tabular_digit_widths(p: &egui::Painter, font: &FontId) -> ([f32; 10], f32) {
    let ctx = p.ctx();
    let key = tabular_digit_widths_key(font, ctx.pixels_per_point());
    if let Some(cached) = ctx.data(|d| d.get_temp::<([f32; 10], f32)>(key)) {
        return cached;
    }
    let fmt = TextFormat {
        font_id: font.clone(),
        ..Default::default()
    };
    let widths: [f32; 10] = std::array::from_fn(|i| {
        let ch = (b'0' + i as u8) as char;
        let mut digit_job = LayoutJob::single_section(ch.to_string(), fmt.clone());
        digit_job.round_output_to_gui = false;
        p.layout_job(digit_job).size().x
    });
    let cell_w = widths.iter().copied().fold(0.0f32, f32::max);
    let entry = (widths, cell_w);
    ctx.data_mut(|d| d.insert_temp(key, entry));
    entry
}

/// Lays out `text` with each ASCII digit (`0`–`9`) centered in a fixed advance
/// cell equal to the widest digit in `font`, keeping punctuation, spaces, and
/// units at their native widths.
fn layout_tabular(
    p: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
) -> Arc<egui::Galley> {
    if !text.bytes().any(|b| b.is_ascii_digit()) {
        return p.layout_no_wrap(text.to_string(), font, color);
    }
    let fmt = TextFormat {
        font_id: font,
        color,
        ..Default::default()
    };
    let (widths, cell_w) = tabular_digit_widths(p, &fmt.font_id);

    let mut job = LayoutJob {
        round_output_to_gui: false,
        ..Default::default()
    };
    let mut pending_pad = 0.0f32;
    let mut run_start: Option<usize> = None;

    let push_section = |job: &mut LayoutJob, slice: &str, leading_space: f32| {
        let start = job.text.len();
        job.text.push_str(slice);
        let end = job.text.len();
        job.sections.push(LayoutSection {
            leading_space,
            ..LayoutSection::new(ByteIndex(start)..ByteIndex(end), fmt.clone())
        });
    };

    for (idx, ch) in text.char_indices() {
        if ch.is_ascii_digit() {
            if let Some(start) = run_start.take() {
                push_section(&mut job, &text[start..idx], pending_pad);
                pending_pad = 0.0;
            }
            let d = (ch as u8 - b'0') as usize;
            let extra = (cell_w - widths[d]).max(0.0);
            let left = extra * 0.5;
            let right = extra - left;
            push_section(&mut job, &text[idx..idx + 1], pending_pad + left);
            pending_pad = right;
        } else if run_start.is_none() {
            run_start = Some(idx);
        }
    }
    if let Some(start) = run_start {
        push_section(&mut job, &text[start..], pending_pad);
    } else if pending_pad > 0.0 {
        push_section(&mut job, "", pending_pad);
    }

    p.layout_job(job)
}

fn paint_tabular(
    p: &egui::Painter,
    pos: Pos2,
    anchor: Align2,
    text: &str,
    font: FontId,
    color: Color32,
) -> Rect {
    if !text.bytes().any(|b| b.is_ascii_digit()) {
        return p.text(pos, anchor, text, font, color);
    }
    let galley = layout_tabular(p, text, font, color);
    let rect = anchor.anchor_size(pos, galley.size());
    p.galley(rect.min, galley, color);
    rect
}

/// Size, right-aligned on the fixed size column: never truncated, never moved.
fn size_text(p: &egui::Painter, row: Rect, text: &str, color: Color32) {
    paint_tabular(
        p,
        Pos2::new(row.max.x - 40.0, row.center().y),
        Align2::RIGHT_CENTER,
        text,
        FontId::new(15.0, semi()),
        color,
    );
}

fn blend(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| -> u8 {
        (x as f32 + (y as f32 - x as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgba_unmultiplied(
        lerp(a.r(), b.r()),
        lerp(a.g(), b.g()),
        lerp(a.b(), b.b()),
        lerp(a.a(), b.a()),
    )
}

fn paint_vgradient(p: &egui::Painter, rect: Rect, top: Color32, bottom: Color32) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.left_top(), top);
    mesh.colored_vertex(rect.right_top(), top);
    mesh.colored_vertex(rect.right_bottom(), bottom);
    mesh.colored_vertex(rect.left_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.add(Shape::mesh(mesh));
}

fn paint_vgradient_3(
    p: &egui::Painter,
    rect: Rect,
    top: Color32,
    mid: Color32,
    bottom: Color32,
    mid_frac: f32,
) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let my = rect.min.y + rect.height() * mid_frac.clamp(0.0, 1.0);
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.left_top(), top);
    mesh.colored_vertex(rect.right_top(), top);
    mesh.colored_vertex(Pos2::new(rect.right(), my), mid);
    mesh.colored_vertex(Pos2::new(rect.left(), my), mid);
    mesh.colored_vertex(rect.right_bottom(), bottom);
    mesh.colored_vertex(rect.left_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    mesh.add_triangle(3, 2, 4);
    mesh.add_triangle(3, 4, 5);
    p.add(Shape::mesh(mesh));
}

/// Subtle `SHALLOWS` progress sweep along a horizontal edge while an operation
/// is active, or a calm static hairline when OS reduced motion is active or
/// sweep animation is paused (unfocused, minimized, occluded, or waiting on an
/// external uninstaller).
fn paint_progress_edge(
    p: &egui::Painter,
    edge: Rect,
    phase: f32,
    alpha: f32,
    static_hairline: bool,
) {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= 0.001 || edge.width() <= 0.0 || edge.height() <= 0.0 {
        return;
    }
    if static_hairline {
        p.rect_filled(edge, 0.0, SHALLOWS.gamma_multiply(0.55 * alpha));
        return;
    }
    p.rect_filled(edge, 0.0, SHALLOWS.gamma_multiply(0.14 * alpha));
    let w = (edge.width() * 0.34).max(28.0);
    let center_x = (edge.min.x - w * 0.5) + (edge.width() + w) * phase.clamp(0.0, 1.0);
    let left_x = (center_x - w * 0.5).clamp(edge.min.x, edge.max.x);
    let mid_x = center_x.clamp(edge.min.x, edge.max.x);
    let right_x = (center_x + w * 0.5).clamp(edge.min.x, edge.max.x);
    let edge_color = |x: f32| -> Color32 {
        let dist = ((x - center_x).abs() / (w * 0.5)).clamp(0.0, 1.0);
        let intensity = (1.0 - dist) * (1.0 - dist);
        SHALLOWS.gamma_multiply(0.92 * alpha * intensity)
    };
    let mut mesh = Mesh::default();
    let cl = edge_color(left_x);
    let cm = edge_color(mid_x);
    let cr = edge_color(right_x);
    if mid_x > left_x {
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(Pos2::new(left_x, edge.min.y), cl);
        mesh.colored_vertex(Pos2::new(mid_x, edge.min.y), cm);
        mesh.colored_vertex(Pos2::new(mid_x, edge.max.y), cm);
        mesh.colored_vertex(Pos2::new(left_x, edge.max.y), cl);
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base, base + 2, base + 3);
    }
    if right_x > mid_x {
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(Pos2::new(mid_x, edge.min.y), cm);
        mesh.colored_vertex(Pos2::new(right_x, edge.min.y), cr);
        mesh.colored_vertex(Pos2::new(right_x, edge.max.y), cr);
        mesh.colored_vertex(Pos2::new(mid_x, edge.max.y), cm);
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base, base + 2, base + 3);
    }
    if !mesh.indices.is_empty() {
        p.add(Shape::mesh(mesh));
    }
}

/// Clipped vertical reveal helper using cubic ease-out openness (`0.0..=1.0`).
fn reveal(ui: &mut Ui, id: Id, open: bool, duration: f32, add_body: impl FnOnce(&mut Ui)) {
    let openness = motion::animate_bool(ui.ctx(), id.with("open"), open, duration);
    if openness <= 0.0 {
        return;
    }
    let h_id = id.with("height");
    if openness >= 1.0 {
        let resp = ui.scope_builder(UiBuilder::new(), add_body);
        ui.ctx()
            .data_mut(|d| d.insert_temp(h_id, resp.response.rect.height()));
        return;
    }
    let prev_h: Option<f32> = ui.ctx().data(|d| d.get_temp(h_id));
    let avail_w = ui.available_width();
    let clipped_h = prev_h.map_or(0.0, |h| (h * openness).max(0.0));
    let (alloc_rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, clipped_h), Sense::hover());
    let child_max_h = prev_h.unwrap_or(10_000.0).max(clipped_h).max(1.0);
    let mut child_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(Rect::from_min_size(
                alloc_rect.min,
                Vec2::new(avail_w, child_max_h),
            ))
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    let clip = if prev_h.is_some() {
        ui.clip_rect().intersect(alloc_rect)
    } else {
        Rect::NOTHING
    };
    child_ui.set_clip_rect(clip);
    add_body(&mut child_ui);
    let measured_h = child_ui.min_rect().height();
    child_ui.ctx().data_mut(|d| d.insert_temp(h_id, measured_h));
}

fn disclosure_rotated(p: &egui::Painter, c: Pos2, openness: f32, scale: f32) {
    let angle = openness.clamp(0.0, 1.0) * std::f32::consts::FRAC_PI_2;
    let (sin, cos) = angle.sin_cos();
    let base = [(-2.0f32, -4.0f32), (3.0, 0.0), (-2.0, 4.0)];
    let pts = base
        .into_iter()
        .map(|(x, y)| {
            let (sx, sy) = (x * scale, y * scale);
            c + Vec2::new(sx * cos - sy * sin, sx * sin + sy * cos)
        })
        .collect();
    p.add(Shape::convex_polygon(pts, MIST, Stroke::NONE));
}

fn dock_clean_id() -> egui::Id {
    egui::Id::NULL.with("mopper-dock-clean")
}

fn close_guard_keep_id() -> egui::Id {
    egui::Id::NULL.with("mopper-close-guard-keep")
}

fn close_guard_stop_id() -> egui::Id {
    egui::Id::NULL.with("mopper-close-guard-stop")
}

fn uninstall_link_id(k: usize) -> egui::Id {
    egui::Id::NULL.with(("mopper-uninstall", k))
}

fn disclosure(p: &egui::Painter, row: Rect, openness: f32) {
    let c = Pos2::new(row.max.x - 22.0, row.center().y);
    disclosure_rotated(p, c, openness, 1.0);
}

/// 0 = empty, 1 = some, 2 = all. Neutral colours: selection is not confidence.
fn checkbox(ui: &Ui, r: Rect, state: u8, enabled: bool, resp: &egui::Response, ctrl: ControlState) {
    let p = ui.painter();
    match state {
        2 => {
            let fill = if ctrl.pressed { MIST } else { FOAM };
            p.rect_filled(r, 4.0, fill);
            if ctrl.hovered && !ctrl.pressed {
                p.rect_stroke(
                    r,
                    4.0,
                    Stroke::new(2.0, SHALLOWS),
                    egui::StrokeKind::Outside,
                );
            }
            let s = Stroke::new(2.0, ABYSS);
            let c = r.center();
            p.line_segment([c + Vec2::new(-4.5, 0.0), c + Vec2::new(-1.5, 3.5)], s);
            p.line_segment([c + Vec2::new(-1.5, 3.5), c + Vec2::new(4.5, -3.5)], s);
        }
        1 => {
            let fill = if ctrl.pressed {
                ABYSS
            } else if ctrl.hovered {
                CURRENT
            } else {
                SHORE
            };
            let border = if ctrl.hovered && !ctrl.pressed {
                SHALLOWS
            } else {
                OUTLINE
            };
            p.rect_filled(r, 4.0, fill);
            p.rect_stroke(r, 4.0, Stroke::new(2.0, border), egui::StrokeKind::Inside);
            p.line_segment(
                [
                    r.center() + Vec2::new(-4.0, 0.0),
                    r.center() + Vec2::new(4.0, 0.0),
                ],
                Stroke::new(2.0, FOAM),
            );
        }
        _ => {
            if ctrl.pressed {
                p.rect_filled(r, 4.0, ABYSS);
            } else if ctrl.hovered {
                p.rect_filled(r, 4.0, CURRENT);
            }
            let border = if ctrl.hovered && !ctrl.pressed {
                SHALLOWS
            } else {
                OUTLINE
            };
            p.rect_stroke(r, 4.0, Stroke::new(2.0, border), egui::StrokeKind::Inside);
        }
    }
    if enabled {
        paint_focus_ring(ui, r.expand(3.0), 4.0, resp);
    }
}

/// Shared accessible checkbox helper (0 = unchecked, 1 = mixed, 2 = checked).
fn paint_check_box(
    ui: &Ui,
    rect: Rect,
    resp: &egui::Response,
    state: u8,
    enabled: bool,
    label: &str,
) {
    checkbox(
        ui,
        rect,
        state,
        enabled,
        resp,
        ControlState::of(ui, resp, enabled),
    );
    let toggled = match state {
        2 => a11y::Toggled::True,
        1 => a11y::Toggled::Mixed,
        _ => a11y::Toggled::False,
    };
    a11y::checkbox(resp, label, toggled, enabled);
}

fn check_box(
    ui: &mut Ui,
    rect: Rect,
    id: egui::Id,
    state: u8,
    enabled: bool,
    label: &str,
) -> egui::Response {
    let resp = ui.interact(
        rect.expand(6.0),
        id,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    paint_check_box(ui, rect, &resp, state, enabled, label);
    resp
}

struct CardHeader<'a> {
    title: &'a str,
    muted: &'a str,
    sub: &'a str,
    size: Option<&'a str>,
    a11y_label: &'a str,
}

/// Shared accessible disclosure card header (What grew, Windows-managed storage, Installed apps).
fn disclosure_header(ui: &mut Ui, m: Motion, open: bool, h: &CardHeader<'_>) -> egui::Response {
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 50.0), Sense::click());
    let p = ui.painter();
    paint_card_header(ui, rect, open, &resp, ControlState::of(ui, &resp, true));
    p.galley(
        Pos2::new(rect.min.x + 16.0, rect.min.y + 7.0),
        p.layout_job(two_tone(h.title, h.muted, 15.0, 13.0)),
        FOAM,
    );
    let w = rect.width() - 16.0 - SIZE_COL - 40.0;
    p.galley(
        Pos2::new(rect.min.x + 16.0, rect.min.y + 27.0),
        trunc(p, h.sub, 13.0, MIST, w, false),
        MIST,
    );
    if let Some(s) = h.size {
        size_text(p, rect, s, FOAM);
    }
    disclosure(
        p,
        rect,
        motion::animate_bool(ui.ctx(), resp.id.with("chev"), open, m.chevron()),
    );
    a11y::disclosure(&resp, h.a11y_label, open);
    resp
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FindingRowAction {
    None,
    ToggleCheck,
    ToggleOpen,
}

/// Shared accessible finding row preserving the 112 px size column and non-truncating consequence text.
#[allow(clippy::too_many_arguments)]
fn finding_row(
    ui: &mut Ui,
    id_key: usize,
    title: &str,
    consequence: &str,
    size: &str,
    selectable: bool,
    checked: bool,
    open: bool,
    narrow: bool,
    scroll_here: bool,
    openness: f32,
) -> FindingRowAction {
    // Lay out the consequence first: the row grows to fit it (decision 8),
    // it is never cut off.
    let width = ui.available_width();
    let title_w = if narrow { 200.0 } else { 230.0 };
    let cons_dx = 50.0 + title_w + 12.0;
    let cons_w = row_mid_width(width, cons_dx, 0.0);
    let cons = (cons_w > ROW_MID_MIN_W).then(|| wrap_mist(ui, consequence.to_string(), cons_w));
    let h = cons
        .as_ref()
        .map_or(ROW_H, |g| (g.size().y + 18.0).max(ROW_H));
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, h), Sense::hover());
    if scroll_here {
        ui.scroll_to_rect(rect, Some(egui::Align::Center));
    }
    let b = Rect::from_center_size(
        Pos2::new(rect.min.x + 29.0, rect.center().y),
        Vec2::splat(18.0),
    );
    let row_rect = Rect::from_min_max(
        Pos2::new(
            if selectable {
                b.max.x + 8.0
            } else {
                rect.min.x
            },
            rect.min.y,
        ),
        rect.max,
    );

    // Register checkbox before row so Tab traverses left-to-right without overlapping hitboxes.
    let cb_resp = selectable.then(|| {
        ui.interact(
            b.expand(8.0),
            ui.scope_id().with(("cb", id_key)),
            Sense::click(),
        )
    });
    let row_resp = ui.interact(
        row_rect,
        ui.scope_id().with(("row", id_key)),
        Sense::click(),
    );

    paint_row_bg(
        ui,
        rect,
        0.0,
        open,
        true,
        &row_resp,
        ControlState::of(ui, &row_resp, true),
    );
    if let Some(cb) = &cb_resp {
        paint_check_box(
            ui,
            b,
            cb,
            if checked { 2 } else { 0 },
            true,
            &format!("Select {title}"),
        );
    }
    let p = ui.painter();
    let tg = trunc(p, title, 15.0, FOAM, title_w, false);
    let cut = tg.elided;
    p.galley(
        Pos2::new(rect.min.x + 50.0, rect.center().y - tg.size().y / 2.0),
        tg,
        FOAM,
    );
    if let Some(g) = cons {
        p.galley(
            Pos2::new(rect.min.x + cons_dx, rect.center().y - g.size().y / 2.0),
            g,
            MIST,
        );
    }
    size_text(p, rect, size, FOAM);
    disclosure(p, rect, openness);
    a11y::disclosure(&row_resp, &format!("{title}, {consequence}, {size}"), open);
    if cut {
        accessible_tooltip(&row_resp, title);
    }

    if cb_resp.as_ref().is_some_and(egui::Response::clicked)
        || (selectable
            && row_resp.has_focus()
            && ui
                .ctx()
                .input_mut(|inp| inp.consume_key(egui::Modifiers::NONE, egui::Key::Space)))
    {
        FindingRowAction::ToggleCheck
    } else if row_resp.clicked() {
        FindingRowAction::ToggleOpen
    } else {
        FindingRowAction::None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DriveRowAction {
    None,
    Select,
    Scan,
}

/// Shared accessible drive row in the left column / narrow details.
fn drive_row(ui: &mut Ui, idx: usize, d: &DriveState) -> DriveRowAction {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 44.0), Sense::hover());
    let can_scan = matches!(
        d.status,
        DriveStatus::NotScanned | DriveStatus::Failed(_) | DriveStatus::Stopped
    );
    let scan_rect = can_scan.then(|| {
        Rect::from_min_size(
            Pos2::new(rect.max.x - 52.0, rect.center().y - 12.0),
            Vec2::new(48.0, 24.0),
        )
    });
    let row_rect = match scan_rect {
        Some(sr) => Rect::from_min_max(
            rect.min,
            Pos2::new((sr.min.x - 4.0).max(rect.min.x), rect.max.y),
        ),
        None => rect,
    };

    let resp = ui.interact(row_rect, ui.scope_id().with(("drive", idx)), Sense::click());
    let p = ui.painter();
    paint_row_bg(
        ui,
        rect,
        6.0,
        false,
        true,
        &resp,
        ControlState::of(ui, &resp, true),
    );
    let t = Rect::from_min_size(
        Pos2::new(rect.min.x + 4.0, rect.center().y - 13.0),
        Vec2::new(18.0, 26.0),
    );
    mini_tank(p, t, d);
    let x = t.max.x + 12.0;
    let label = if d.info.label.is_empty() {
        kind_name(d.info.kind).to_string()
    } else {
        d.info.label.clone()
    };
    let letter = d.letter();
    let job = two_tone(&letter, &format!("  {label}"), 15.0, 13.0);
    p.galley(Pos2::new(x, rect.min.y + 4.0), p.layout_job(job), FOAM);
    let sub = if d.info.total == 0 {
        match &d.status {
            DriveStatus::Failed(_) => "Couldn't be read".into(),
            DriveStatus::Scanning(_) | DriveStatus::Queued => "Scanning…".into(),
            _ => "Not scanned yet".into(),
        }
    } else {
        format!("{} free of {}", amount(d.info.free), amount(d.info.total))
    };
    p.text(
        Pos2::new(x, rect.min.y + 32.0),
        Align2::LEFT_CENTER,
        &sub,
        FontId::proportional(13.0),
        MIST,
    );
    let acc_label = format!("{letter} {label}, {sub}");
    a11y::toggle_button(&resp, &acc_label, false);

    if let Some(sr) = scan_rect {
        let lbl = if matches!(d.status, DriveStatus::Failed(_)) {
            "Retry"
        } else {
            "Scan"
        };
        let scan_resp = link_in_rect(
            ui,
            sr,
            ui.scope_id().with(("scan", idx)),
            lbl,
            &format!("{lbl} {letter}"),
            13.0,
            SHALLOWS,
            true,
            None,
        );
        if scan_resp.clicked() {
            return DriveRowAction::Scan;
        }
    }
    if resp.clicked() {
        DriveRowAction::Select
    } else {
        DriveRowAction::None
    }
}

fn mini_tank(p: &egui::Painter, r: Rect, d: &DriveState) {
    let frac = if d.info.total == 0 {
        0.0
    } else {
        (1.0 - d.info.free as f32 / d.info.total as f32).clamp(0.0, 1.0)
    };
    let inner = r.shrink(2.0);
    p.rect_filled(inner, 2.0, DEEP);
    let fill_h = inner.height() * frac;
    if fill_h > 0.5 {
        let fill = Rect::from_min_max(Pos2::new(inner.min.x, inner.max.y - fill_h), inner.max);
        paint_vgradient(p, fill, WATER, blend(CURRENT, DEEP, 0.75));
        if fill_h > 2.0 {
            p.line_segment(
                [
                    Pos2::new(inner.min.x, fill.min.y + 0.5),
                    Pos2::new(inner.max.x, fill.min.y + 0.5),
                ],
                Stroke::new(1.0, SHALLOWS.gamma_multiply(0.65)),
            );
        }
    }
    p.rect_stroke(r, 3.0, Stroke::new(2.0, OUTLINE), egui::StrokeKind::Inside);
}

/// One row inside the *Inspected folder* card. Reserves `SIZE_COL` on the right
/// first so sizes never truncate or clip.
fn inspect_item_row(ui: &mut Ui, name: &str, size: &str, is_dir: bool) -> bool {
    let h = if is_dir { 34.0 } else { 30.0 };
    let width = ui.available_width();
    let name_w = (width - 4.0 - SIZE_COL - 12.0 - 24.0).max(40.0);
    let color = if is_dir { FOAM } else { MIST };
    let ng = trunc(ui.painter(), name, 13.0, color, name_w, false);
    let cut = ng.elided;
    let sense = if is_dir {
        Sense::click()
    } else if cut {
        Sense::focusable_noninteractive()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, h), sense);
    if is_dir && resp.gained_focus() {
        resp.scroll_to_me(None);
    }
    let state = ControlState::of(ui, &resp, is_dir);
    paint_row_bg(ui, rect, 4.0, false, is_dir, &resp, state);
    let p = ui.painter();
    if is_dir {
        let c = Pos2::new(rect.min.x + 10.0, rect.center().y);
        let pts = vec![
            c + Vec2::new(-2.0, -4.0),
            c + Vec2::new(3.0, 0.0),
            c + Vec2::new(-2.0, 4.0),
        ];
        p.add(Shape::convex_polygon(pts, MIST, Stroke::NONE));
    }
    let name_x = rect.min.x + 24.0;
    let size_right = rect.max.x - 4.0;
    p.galley(
        Pos2::new(name_x, rect.center().y - ng.size().y / 2.0),
        ng,
        color,
    );
    p.text(
        Pos2::new(size_right, rect.center().y),
        Align2::RIGHT_CENTER,
        size,
        FontId::proportional(13.0),
        color,
    );
    if !is_dir && cut {
        paint_focus_ring(ui, rect, 4.0, &resp);
    }
    if cut {
        accessible_tooltip(&resp, name);
    }
    is_dir && resp.clicked()
}

/// Water-styled drop overlay shown while dragging files/folders over Mopper.
fn drop_overlay(ctx: &egui::Context) {
    let screen = ctx.content_rect();
    let p = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::unique("drop-overlay"),
    ));
    p.rect_filled(
        screen,
        0.0,
        Color32::from_rgba_unmultiplied(ABYSS.r(), ABYSS.g(), ABYSS.b(), 210),
    );
    let card = Rect::from_center_size(
        screen.center(),
        Vec2::new(420.0f32.min(screen.width() - 32.0), 116.0),
    );
    p.rect_filled(card, 10.0, DEEP);
    p.rect_stroke(
        card,
        10.0,
        Stroke::new(2.0, SHALLOWS),
        egui::StrokeKind::Inside,
    );
    p.text(
        Pos2::new(card.center().x, card.center().y - 12.0),
        Align2::CENTER_CENTER,
        "Drop a folder to inspect it",
        FontId::new(18.0, semi()),
        FOAM,
    );
    p.text(
        Pos2::new(card.center().x, card.center().y + 16.0),
        Align2::CENTER_CENTER,
        "Mopper measures only that folder and changes nothing.",
        FontId::proportional(13.0),
        MIST,
    );
}

struct FolderRow<'a> {
    name: &'a str,
    bytes: u64,
    partial: bool,
    can_open: bool,
    open: bool,
    openness: f32,
    depth: usize,
}

/// One line of the largest-folders list. Returns true when clicked.
fn folder_row(ui: &mut Ui, row: FolderRow<'_>) -> bool {
    let FolderRow {
        name,
        bytes,
        partial,
        can_open,
        open,
        openness,
        depth,
    } = row;
    let h = if depth == 0 { 30.0 } else { 24.0 };
    let width = ui.available_width();
    let size = format!("{}{}", if partial { "≥\u{a0}" } else { "" }, amount(bytes));
    let fs = if depth == 0 { 13.0 } else { 12.0 };
    let font_color = if depth == 0 {
        FOAM
    } else {
        FOAM.gamma_multiply(0.92)
    };
    let x_off = 6.0 + 10.0 * depth as f32;
    let name_x_off = x_off + 16.0;
    let (sg, ng) = {
        let p = ui.painter();
        let sg = layout_tabular(p, &size, FontId::proportional(fs), MIST);
        let name_w = width - 6.0 - sg.size().x - 8.0 - name_x_off;
        let ng = trunc(
            p,
            name,
            fs,
            font_color,
            name_w.max(20.0),
            open && depth == 0,
        );
        (sg, ng)
    };
    let cut = ng.elided;
    let sense = if can_open {
        Sense::click()
    } else if cut {
        Sense::focusable_noninteractive()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, h), sense);
    let state = ControlState::of(ui, &resp, can_open);
    paint_row_bg(ui, rect, 6.0, open && depth == 0, can_open, &resp, state);
    let p = ui.painter();
    let x = rect.min.x + x_off;
    if can_open {
        let c = Pos2::new(x + 4.0, rect.center().y);
        disclosure_rotated(p, c, openness, 0.85);
    }
    p.galley(
        Pos2::new(rect.min.x + name_x_off, rect.center().y - ng.size().y / 2.0),
        ng,
        font_color,
    );
    let size_rect =
        Align2::RIGHT_CENTER.anchor_size(Pos2::new(rect.max.x - 6.0, rect.center().y), sg.size());
    p.galley(size_rect.min, sg, MIST);
    if !can_open && cut {
        paint_focus_ring(ui, rect, 6.0, &resp);
    }
    if cut {
        accessible_tooltip(&resp, name);
    }
    if can_open {
        a11y::disclosure(&resp, &format!("{name}, {size}"), open);
    } else {
        a11y::static_text(&resp, &format!("{name}, {size}"));
    }
    can_open && resp.clicked()
}

/// Tooltip text for an *Installed apps* row when its name or subtitle is
/// clipped. Returns `None` when nothing is elided.
fn app_row_tooltip(
    name: &str,
    about: &str,
    name_elided: bool,
    about_elided: bool,
) -> Option<String> {
    match (name_elided, about_elided && !about.is_empty()) {
        (false, false) => None,
        (true, false) => Some(name.to_string()),
        (_, true) => Some(format!("{name}\n{about}")),
    }
}

fn legend(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 16.0), Sense::hover());
    let p = ui.painter();
    let y = r.center().y;
    p.line_segment(
        [Pos2::new(r.min.x, y), Pos2::new(r.min.x + 14.0, y)],
        Stroke::new(2.0, FOAM),
    );
    let g = p.layout_no_wrap("now".into(), FontId::proportional(12.0), MIST);
    let w = g.size().x;
    p.galley(Pos2::new(r.min.x + 20.0, y - g.size().y / 2.0), g, MIST);
    let x = r.min.x + 20.0 + w + 14.0;
    p.extend(Shape::dashed_line(
        &[Pos2::new(x, y), Pos2::new(x + 14.0, y)],
        Stroke::new(2.0, SHALLOWS),
        4.0,
        3.0,
    ));
    p.text(
        Pos2::new(x + 20.0, y),
        Align2::LEFT_CENTER,
        "after selection",
        FontId::proportional(12.0),
        MIST,
    );
}

fn hline(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(r, 0.0, SHORE);
}

fn note_row(ui: &mut Ui, text: &str) {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::hover());
    ui.painter().text(
        Pos2::new(r.min.x + 50.0, r.center().y),
        Align2::LEFT_CENTER,
        text,
        FontId::proportional(13.0),
        MIST,
    );
    a11y::static_text(&resp, text);
}

fn add_measured_unsorted(
    tree: &mut DirNode,
    root: &std::path::Path,
    path: &std::path::Path,
    m: &elevated::Measured,
) -> bool {
    const KEEP: u64 = 1024 * 1024;
    let Ok(rel) = path.strip_prefix(root) else {
        return false;
    };
    let mut comps = rel.components().peekable();
    if comps.peek().is_none() {
        return false;
    }
    let mut node = tree;
    loop {
        node.bytes += m.bytes;
        node.files += m.files;
        node.newest = node.newest.max(m.newest);
        node.unreadable = (node.unreadable + m.unreadable).saturating_sub(1);
        let Some(comp) = comps.next() else {
            // This is the folder itself: what's inside isn't broken down. A
            // folder an administrator couldn't list either stays marked.
            node.other_bytes += m.bytes;
            node.denied &= !m.listed;
            return true;
        };
        let first = comp.as_os_str().to_string_lossy();
        let child_idx = node
            .children
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(&first));
        if let Some(idx) = child_idx {
            node = &mut node.children[idx];
        } else if comps.peek().is_none() && m.bytes >= KEEP {
            node.children.push(DirNode {
                name: first.into_owned(),
                bytes: m.bytes,
                files: m.files,
                newest: m.newest,
                other_bytes: m.bytes,
                unreadable: m.unreadable,
                denied: !m.listed,
                ..Default::default()
            });
            return true;
        } else {
            node.other_bytes += m.bytes;
            return true;
        }
    }
}

fn sort_dir_tree(node: &mut DirNode) {
    node.children.sort_by_key(|a| std::cmp::Reverse(a.bytes));
    for child in &mut node.children {
        sort_dir_tree(child);
    }
}

/// Adds a folder measured as administrator to a drive's tree: to every
/// folder above it that the tree has; then as that folder's own entry when
/// it is big enough and directly inside one the tree has, or else as files
/// there. Each folder on the way loses the one unreadable folder this was
/// and gains whatever an administrator couldn't read either.
#[cfg(test)]
fn add_measured(
    tree: &mut DirNode,
    root: &std::path::Path,
    path: &std::path::Path,
    m: &elevated::Measured,
) {
    if add_measured_unsorted(tree, root, path, m) {
        sort_dir_tree(tree);
    }
}

fn small_note(ui: &mut Ui, text: &str, indent: f32) {
    ui.horizontal(|ui| {
        ui.add_space(indent);
        ui.label(RichText::new(text).size(12.0).color(MIST));
    });
}

/// Show a WCAG 2.2 SC 2.1.1 / 1.4.13 accessible tooltip for `resp`.
///
/// Opens on pointer hover or keyboard focus, stays open while the pointer
/// moves onto the tooltip popup (hoverable, SCR39 / F95), persists with no
/// auto-hide timeout, and dismisses on Escape without moving keyboard focus
/// off the trigger widget or leaking Escape to unrelated handlers.
fn accessible_tooltip(resp: &egui::Response, text: &str) {
    let ctx = &resp.ctx;
    let id = resp.id;
    let dismiss_key = id.with("accessible_tooltip_dismissed");
    let rect_key = id.with("accessible_tooltip_rect");

    let prev_rect = ctx.data(|d| d.get_temp::<Rect>(rect_key));
    let was_open = prev_rect.is_some();

    let pointer_pos = ctx.input(|i| i.pointer.hover_pos());
    let over_trigger =
        resp.hovered() || (was_open && pointer_pos.is_some_and(|p| resp.rect.contains(p)));
    let over_tooltip = prev_rect.is_some_and(|tr| {
        pointer_pos.is_some_and(|p| {
            tr.contains(p) || (tr.expand(5.0).contains(p) && resp.rect.expand(5.0).contains(p))
        })
    });
    let hovered = over_trigger || over_tooltip;

    let mut focused = resp.has_focus();
    let mut dismissed = ctx.data(|d| d.get_temp::<egui::Id>(dismiss_key) == Some(id));

    if was_open
        && (hovered || focused || resp.lost_focus())
        && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        dismissed = true;
        ctx.data_mut(|d| d.insert_temp(dismiss_key, id));
        if resp.lost_focus() {
            resp.request_focus();
            focused = true;
        }
    }

    if !hovered && !focused && dismissed {
        ctx.data_mut(|d| d.remove::<egui::Id>(dismiss_key));
        dismissed = false;
    }

    let should_open = (hovered || focused) && !dismissed;

    if focused {
        ctx.memory_mut(|m| {
            m.set_focus_lock_filter(
                id,
                egui::EventFilter {
                    escape: should_open,
                    ..Default::default()
                },
            );
        });
    }

    if should_open {
        let shown = egui::Tooltip::for_widget(resp)
            .accessible_name(text)
            .show(|ui| {
                ui.label(text);
            });
        if let Some(inner) = shown {
            ctx.data_mut(|d| d.insert_temp(rect_key, inner.response.rect));
        }
    } else if was_open {
        ctx.data_mut(|d| d.remove::<Rect>(rect_key));
    }
}

fn small_wrapped(ui: &mut Ui, text: &str, indent: f32) -> egui::Response {
    small_wrapped_tooltip(ui, text, indent, None)
}

fn small_wrapped_tooltip(
    ui: &mut Ui,
    text: &str,
    indent: f32,
    tooltip: Option<&str>,
) -> egui::Response {
    let sense = if tooltip.is_some() {
        Sense::focusable_noninteractive()
    } else {
        Sense::hover()
    };
    let r = ui
        .horizontal_top(|ui| {
            ui.add_space(indent);
            ui.add(
                egui::Label::new(RichText::new(text).size(12.0).color(MIST))
                    .wrap()
                    .sense(sense),
            )
        })
        .inner;
    if let Some(tip) = tooltip {
        paint_focus_ring(ui, r.rect.expand(2.0), 3.0, &r);
        accessible_tooltip(&r, tip);
    }
    ui.add_space(2.0);
    r
}

fn small(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(13.0).color(MIST)).wrap());
}

/// Shared interaction state read from `egui::Response` before painting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ControlState {
    hovered: bool,
    pressed: bool,
    focused: bool,
}

impl ControlState {
    fn of(ui: &Ui, resp: &egui::Response, enabled: bool) -> Self {
        if !enabled {
            return Self::default();
        }
        let hovered = resp.hovered();
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        Self {
            hovered,
            pressed: resp.is_pointer_button_down_on(),
            focused: resp.has_focus() && keyboard_focus_active(ui.ctx()),
        }
    }
}

fn keyboard_focus_id() -> egui::Id {
    egui::Id::NULL.with("mopper_keyboard_focus")
}

fn last_focused_id() -> egui::Id {
    egui::Id::NULL.with("mopper_last_focused")
}

fn last_pointer_pass_id() -> egui::Id {
    egui::Id::NULL.with("mopper_last_pointer_pass")
}

/// Tracks whether the user is currently navigating with the keyboard (or an
/// assistive tool that moves focus programmatically) versus a pointer.
fn update_keyboard_focus_mode(ctx: &egui::Context) {
    let (pointer_pressed, nav_key_pressed) = ctx.input(|i| {
        let pointer = i.pointer.primary_pressed();
        let nav = i.key_pressed(egui::Key::Tab)
            || i.key_pressed(egui::Key::ArrowUp)
            || i.key_pressed(egui::Key::ArrowDown)
            || i.key_pressed(egui::Key::ArrowLeft)
            || i.key_pressed(egui::Key::ArrowRight)
            || i.key_pressed(egui::Key::Enter)
            || i.key_pressed(egui::Key::Space);
        (pointer, nav)
    });
    let pass = ctx.cumulative_pass_nr();
    let focused = ctx.memory(|m| m.focused());
    let (prev_focused, last_pointer_pass) = ctx.data_mut(|d| {
        let prev = d.get_temp::<Option<egui::Id>>(last_focused_id()).flatten();
        d.insert_temp(last_focused_id(), focused);
        let lp = d.get_temp::<u64>(last_pointer_pass_id());
        if pointer_pressed {
            d.insert_temp(last_pointer_pass_id(), pass);
        }
        (prev, lp)
    });
    let recent_pointer =
        pointer_pressed || last_pointer_pass.is_some_and(|lp| pass <= lp.saturating_add(1));
    let focus_changed_without_pointer =
        !recent_pointer && focused.is_some() && focused != prev_focused;

    if nav_key_pressed || focus_changed_without_pointer {
        ctx.data_mut(|d| d.insert_temp(keyboard_focus_id(), true));
    } else if pointer_pressed {
        ctx.data_mut(|d| d.insert_temp(keyboard_focus_id(), false));
    }
}

fn keyboard_focus_active(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(keyboard_focus_id()).unwrap_or(false))
}

/// Paints a 2 px high-contrast keyboard-only focus ring outside `rect`
/// (WCAG 2.2 SC 2.4.7 / 1.4.11 / 2.4.13, Technique G195) and scrolls newly
/// focused controls into view inside their `ScrollArea`.
fn paint_focus_ring(ui: &Ui, rect: Rect, rounding: impl Into<CornerRadius>, resp: &egui::Response) {
    if !keyboard_focus_active(ui.ctx()) {
        return;
    }
    if resp.gained_focus() {
        ui.scroll_to_rect_animation(rect.expand(2.0), None, egui::style::ScrollAnimation::none());
    }
    if resp.has_focus() {
        let clip = ui.clip_rect().expand(2.0);
        ui.painter().with_clip_rect(clip).rect_stroke(
            rect,
            rounding,
            Stroke::new(2.0, SHALLOWS),
            egui::StrokeKind::Outside,
        );
    }
}

fn paint_button(
    ui: &Ui,
    rect: Rect,
    galley: Arc<egui::Galley>,
    filled: bool,
    enabled: bool,
    resp: &egui::Response,
    state: ControlState,
) {
    let p = ui.painter();
    if !enabled {
        p.rect_stroke(rect, 8.0, Stroke::new(1.0, SHORE), egui::StrokeKind::Inside);
        p.galley(rect.center() - galley.size() / 2.0, galley, MIST);
        return;
    }
    if filled {
        let fill = if state.pressed {
            WATER_PRESSED
        } else if state.hovered {
            WATER_HOVER
        } else {
            WATER
        };
        p.rect_filled(rect, 8.0, fill);
    } else {
        if state.pressed {
            p.rect_filled(rect, 8.0, ABYSS);
        } else if state.hovered {
            p.rect_filled(rect, 8.0, CURRENT);
        }
        p.rect_stroke(
            rect,
            8.0,
            Stroke::new(1.0, OUTLINE),
            egui::StrokeKind::Inside,
        );
    }
    p.galley(rect.center() - galley.size() / 2.0, galley, FOAM);
    paint_focus_ring(ui, rect, 8.0, resp);
}

struct LinkRects {
    hit: Rect,
    text: Rect,
}

fn paint_link(
    ui: &Ui,
    rects: LinkRects,
    galley: Arc<egui::Galley>,
    color: Color32,
    enabled: bool,
    resp: &egui::Response,
    state: ControlState,
) {
    let LinkRects {
        hit: hit_rect,
        text: text_rect,
    } = rects;
    let p = ui.painter();
    if !enabled {
        p.galley(text_rect.min, galley, MIST);
        return;
    }
    if state.hovered || state.pressed {
        p.rect_filled(hit_rect, 4.0, color.gamma_multiply(0.10));
    }
    let fg = if state.pressed {
        color.gamma_multiply(0.75)
    } else {
        color
    };
    p.galley(text_rect.min, galley, fg);
    if state.hovered || state.pressed {
        let y = text_rect.max.y.min(hit_rect.max.y - 1.0);
        p.line_segment(
            [Pos2::new(text_rect.min.x, y), Pos2::new(text_rect.max.x, y)],
            Stroke::new(1.0, fg),
        );
    }
    paint_focus_ring(ui, hit_rect, 4.0, resp);
}

fn paint_card_header(ui: &Ui, rect: Rect, open: bool, resp: &egui::Response, state: ControlState) {
    let p = ui.painter();
    let cr = if open {
        CornerRadius {
            nw: 8,
            ne: 8,
            sw: 0,
            se: 0,
        }
    } else {
        CornerRadius::same(8)
    };
    if state.pressed {
        p.rect_filled(rect, cr, ABYSS);
        p.rect_stroke(
            rect,
            cr,
            Stroke::new(1.0, OUTLINE),
            egui::StrokeKind::Inside,
        );
    } else if state.hovered {
        if !open {
            p.rect_filled(rect, cr, CURRENT);
        }
        p.rect_stroke(
            rect,
            cr,
            Stroke::new(1.0, OUTLINE),
            egui::StrokeKind::Inside,
        );
    }
    paint_focus_ring(ui, rect, cr, resp);
}

fn paint_row_bg(
    ui: &Ui,
    rect: Rect,
    rounding: f32,
    open: bool,
    enabled: bool,
    resp: &egui::Response,
    state: ControlState,
) {
    let p = ui.painter();
    if state.pressed {
        p.rect_filled(rect, rounding, DEEP);
    } else if open {
        p.rect_filled(rect, rounding, CURRENT);
        if state.hovered {
            p.rect_stroke(
                rect,
                rounding,
                Stroke::new(1.0, OUTLINE),
                egui::StrokeKind::Inside,
            );
        }
    } else if state.hovered {
        p.rect_filled(rect, rounding, CURRENT);
    }
    if enabled {
        paint_focus_ring(ui, rect, rounding, resp);
    }
}

fn collapsible_card(
    ui: &mut Ui,
    m: Motion,
    open: bool,
    h: &CardHeader<'_>,
    body: impl FnOnce(&mut Ui),
) -> bool {
    let mut clicked = false;
    Frame::new()
        .fill(if open { CURRENT } else { DEEP })
        .stroke(Stroke::new(1.0, SHORE))
        .corner_radius(8.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let header = disclosure_header(ui, m, open, h);
            clicked = header.clicked();
            reveal(ui, header.id, open, m.disclosure(), body);
        });
    clicked
}

fn row_mid_width(row_w: f32, left_dx: f32, extra_right: f32) -> f32 {
    row_w - ROW_RIGHT_RESERVE - left_dx - extra_right
}

fn wrap_mist(ui: &Ui, text: String, max_width: f32) -> Arc<egui::Galley> {
    let mut job = LayoutJob::single_section(
        text,
        TextFormat {
            font_id: FontId::proportional(13.0),
            color: MIST,
            ..Default::default()
        },
    );
    job.wrap.max_width = max_width;
    ui.painter().layout_job(job)
}

/// Paints and interacts with a button inside a caller-chosen rect (used by the dock and `button`).
fn button_in_rect(
    ui: &mut Ui,
    b: Rect,
    id: egui::Id,
    text: &str,
    filled: bool,
    enabled: bool,
    description: Option<&str>,
) -> egui::Response {
    let font = if filled {
        FontId::new(15.0, semi())
    } else {
        FontId::proportional(15.0)
    };
    let g = ui
        .painter()
        .layout_no_wrap(text.into(), font, Color32::PLACEHOLDER);
    let r = ui.interact(
        b,
        id,
        if enabled {
            Sense::click()
        } else if description.is_some() {
            Sense::focusable_noninteractive()
        } else {
            Sense::hover()
        },
    );
    paint_button(
        ui,
        b,
        g,
        filled,
        enabled,
        &r,
        ControlState::of(ui, &r, enabled),
    );
    if !enabled && description.is_some() {
        paint_focus_ring(ui, b, 8.0, &r);
    }
    a11y::button(&r, text, enabled, description);
    r
}

/// A button as the dock draws them: filled for what goes ahead, outlined
/// for the way back.
fn button(ui: &mut Ui, text: &str, filled: bool, enabled: bool) -> bool {
    let font = if filled {
        FontId::new(15.0, semi())
    } else {
        FontId::proportional(15.0)
    };
    let g = ui
        .painter()
        .layout_no_wrap(text.into(), font, if enabled { FOAM } else { MIST });
    let (b, _) = ui.allocate_exact_size(Vec2::new(g.size().x + 40.0, 40.0), Sense::hover());
    let id = ui.scope_id().with(("btn", text));
    let r = button_in_rect(ui, b, id, text, filled, enabled, None);
    enabled && r.clicked()
}

fn bullet(ui: &mut Ui, text: &str) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(RichText::new("·").size(13.0).color(MIST));
        ui.add(egui::Label::new(RichText::new(text).size(13.0).color(MIST)).wrap());
    });
}

fn path_copy_row(ui: &mut Ui, text: &str, copied: bool) -> bool {
    let label = if copied { "Copied" } else { "Copy" };
    let color = if copied { SAFE } else { SHALLOWS };
    let mut clicked = false;
    let frame_resp = Frame::new()
        .fill(ABYSS)
        .stroke(Stroke::new(1.0, SHORE))
        .corner_radius(4.0)
        .inner_margin(Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let copy_w = ui
                    .painter()
                    .layout_no_wrap("Copied".into(), FontId::proportional(12.0), color)
                    .size()
                    .x
                    + 4.0;
                let text_w = (ui.available_width() - copy_w - 8.0).max(40.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(text_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(text_w);
                        ui.add(
                            egui::Label::new(RichText::new(text).size(12.0).color(FOAM))
                                .wrap()
                                .selectable(true),
                        );
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                    if link_color(ui, label, 12.0, color) {
                        clicked = true;
                    }
                });
            });
        });
    let status_resp = ui.interact(
        Rect::from_min_size(frame_resp.response.rect.min, Vec2::ZERO),
        ui.scope_id().with(("path-copy-status", text)),
        Sense::hover(),
    );
    a11y::live_status(&status_resp, if copied { "Copied" } else { "" });
    clicked
}

/// Returns the allocated hit-box size for a text link, enforcing at least
/// `MIN_TARGET x MIN_TARGET` (24x24 logical px, WCAG 2.2 SC 2.5.8).
fn link_hit_size(text_size: Vec2) -> Vec2 {
    Vec2::new(text_size.x.max(MIN_TARGET), text_size.y.max(MIN_TARGET))
}

/// Expands `rect` by `pad` and clamps it to at least `MIN_TARGET x MIN_TARGET`,
/// keeping the hit box centered on `rect.center()` and within `bounds`.
fn min_target_rect(rect: Rect, pad: f32, bounds: Rect) -> Rect {
    let expanded = rect.expand(pad);
    let size = Vec2::new(
        expanded.width().max(MIN_TARGET),
        expanded.height().max(MIN_TARGET),
    );
    let mut r = Rect::from_center_size(rect.center(), size);
    if r.width() <= bounds.width() {
        if r.min.x < bounds.min.x {
            r = r.translate(Vec2::new(bounds.min.x - r.min.x, 0.0));
        } else if r.max.x > bounds.max.x {
            r = r.translate(Vec2::new(bounds.max.x - r.max.x, 0.0));
        }
    } else {
        r.min.x = bounds.min.x;
        r.max.x = bounds.max.x;
    }
    if r.height() <= bounds.height() {
        if r.min.y < bounds.min.y {
            r = r.translate(Vec2::new(0.0, bounds.min.y - r.min.y));
        } else if r.max.y > bounds.max.y {
            r = r.translate(Vec2::new(0.0, bounds.max.y - r.max.y));
        }
    } else {
        r.min.y = bounds.min.y;
        r.max.y = bounds.max.y;
    }
    r
}

fn link(ui: &mut Ui, text: &str, size: f32) -> bool {
    link_color(ui, text, size, SHALLOWS)
}

#[allow(clippy::too_many_arguments)]
fn link_in_rect(
    ui: &mut Ui,
    rect: Rect,
    id: egui::Id,
    text: &str,
    accessible_label: &str,
    size: f32,
    color: Color32,
    enabled: bool,
    description: Option<&str>,
) -> egui::Response {
    let g = ui.painter().layout_no_wrap(
        text.into(),
        FontId::proportional(size),
        Color32::PLACEHOLDER,
    );
    let r = ui.interact(
        rect,
        id,
        if enabled {
            Sense::click()
        } else if description.is_some() {
            Sense::focusable_noninteractive()
        } else {
            Sense::hover()
        },
    );
    let pos = rect.center() - g.size() / 2.0;
    let text_rect = Rect::from_min_size(pos, g.size());
    paint_link(
        ui,
        LinkRects {
            hit: rect,
            text: text_rect,
        },
        g,
        color,
        enabled,
        &r,
        ControlState::of(ui, &r, enabled),
    );
    if !enabled && description.is_some() {
        paint_focus_ring(ui, rect, 4.0, &r);
    }
    a11y::button(&r, accessible_label, enabled, description);
    r
}

fn recovery_link(ui: &mut Ui, action: RecoveryAction, size: f32, c: &mut Clicks) -> bool {
    if link(ui, action.label(), size) {
        action.trigger(c);
        true
    } else {
        false
    }
}

fn recovery_links(ui: &mut Ui, actions: &[RecoveryAction], size: f32, c: &mut Clicks) {
    if actions.is_empty() {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        for &action in actions {
            recovery_link(ui, action, size, c);
        }
    });
}

fn link_color(ui: &mut Ui, text: &str, size: f32, color: Color32) -> bool {
    link_color_response(ui, text, size, color).clicked()
}

fn link_color_response(ui: &mut Ui, text: &str, size: f32, color: Color32) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        text.into(),
        FontId::proportional(size),
        Color32::PLACEHOLDER,
    );
    let text_size = galley.size();
    let (rect, resp) = ui.allocate_exact_size(link_hit_size(text_size), Sense::click());
    a11y::link(&resp, text);
    let text_x = if text_size.x < rect.width() {
        rect.center().x - text_size.x / 2.0
    } else {
        rect.min.x
    };
    let text_rect = Rect::from_min_size(
        Pos2::new(text_x, rect.center().y - text_size.y / 2.0),
        text_size,
    );
    let state = ControlState::of(ui, &resp, true);
    paint_link(
        ui,
        LinkRects {
            hit: rect,
            text: text_rect,
        },
        galley,
        color,
        true,
        &resp,
        state,
    );
    resp
}

fn sort_link(ui: &mut Ui, text: &str, active: bool) -> bool {
    let (font, color) = if active {
        (FontId::new(13.0, semi()), SHALLOWS)
    } else {
        (FontId::proportional(13.0), MIST)
    };
    let g = ui
        .painter()
        .layout_no_wrap(text.into(), font, Color32::PLACEHOLDER);
    let text_size = g.size();
    let (rect, r) = ui.allocate_exact_size(link_hit_size(text_size), Sense::click());
    let text_x = if text_size.x < rect.width() {
        rect.center().x - text_size.x / 2.0
    } else {
        rect.min.x
    };
    let text_pos = Pos2::new(text_x, rect.center().y - text_size.y / 2.0);
    let text_rect = Rect::from_min_size(text_pos, text_size);
    paint_link(
        ui,
        LinkRects {
            hit: rect,
            text: text_rect,
        },
        g,
        color,
        true,
        &r,
        ControlState::of(ui, &r, true),
    );
    a11y::toggle_button(&r, text, active);
    r.clicked()
}

fn chip(ui: &mut Ui, text: &str, on: bool) -> bool {
    let g = ui.painter().layout_no_wrap(
        text.into(),
        FontId::proportional(13.0),
        if on { FOAM } else { MIST },
    );
    let (r, resp) = ui.allocate_exact_size(g.size() + Vec2::new(24.0, 12.0), Sense::click());
    let state = ControlState::of(ui, &resp, true);
    let p = ui.painter();
    let rad = r.height() / 2.0;
    if state.pressed {
        p.rect_filled(r, rad, ABYSS);
    } else if on || state.hovered {
        p.rect_filled(r, rad, CURRENT);
    }
    let border = if on || state.hovered {
        SHALLOWS
    } else {
        OUTLINE
    };
    let border_width = if on { 1.5 } else { 1.0 };
    p.rect_stroke(
        r,
        rad,
        Stroke::new(border_width, border),
        egui::StrokeKind::Inside,
    );
    p.galley(r.center() - g.size() / 2.0, g, FOAM);
    paint_focus_ring(ui, r, rad, &resp);
    a11y::toggle_button(&resp, text, on);
    resp.clicked()
}

fn two_tone(a: &str, b: &str, size_a: f32, size_b: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.append(
        a,
        0.0,
        TextFormat {
            font_id: FontId::new(size_a, semi()),
            color: FOAM,
            ..Default::default()
        },
    );
    job.append(
        b,
        0.0,
        TextFormat {
            font_id: FontId::proportional(size_b),
            color: MIST,
            ..Default::default()
        },
    );
    job
}

/// Single-line text, cut with "…" to fit `max_w`.
fn trunc(
    p: &egui::Painter,
    text: &str,
    size: f32,
    color: Color32,
    max_w: f32,
    strong: bool,
) -> Arc<egui::Galley> {
    let family = if strong {
        semi()
    } else {
        FontFamily::Proportional
    };
    let mut job = LayoutJob::single_section(
        text.to_string(),
        TextFormat {
            font_id: FontId::new(size, family),
            color,
            ..Default::default()
        },
    );
    job.wrap.max_width = max_w;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job)
}

fn node_at<'a>(root: &'a DirNode, path: &[String]) -> Option<&'a DirNode> {
    let mut n = root;
    for c in path {
        n = n.child(c)?;
    }
    Some(n)
}

fn kind_name(k: DriveKind) -> &'static str {
    match k {
        DriveKind::Internal => "Internal drive",
        DriveKind::Removable => "USB drive",
        DriveKind::Network => "Network drive",
        DriveKind::Other => "Drive",
    }
}

/// Builds font definitions preferring Windows 11's variable `SegUIVar.ttf`
/// (regular text, semibold text, semibold display), falling back to legacy
/// `segoeui.ttf` / `seguisb.ttf`, and finally egui's defaults.
fn build_fonts(fonts_dir: Option<&Path>) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let mut prop = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();

    if let Some(bytes) = fonts_dir.and_then(|dir| std::fs::read(dir.join("SegUIVar.ttf")).ok()) {
        let base = FontData::from_owned(bytes);
        let with_axes = |wght: f32, opsz: f32| {
            Arc::new(base.clone().tweak(FontTweak {
                coords: VariationCoords::new([(b"wght", wght), (b"opsz", opsz)]),
                ..Default::default()
            }))
        };
        fonts
            .font_data
            .insert("segoe-var-reg".into(), with_axes(400.0, 10.5));
        fonts
            .font_data
            .insert("segoe-var-semi".into(), with_axes(600.0, 10.5));
        fonts
            .font_data
            .insert("segoe-var-display".into(), with_axes(600.0, 36.0));
        let mut semi_list = prop.clone();
        let mut display_list = prop.clone();
        prop.insert(0, "segoe-var-reg".into());
        semi_list.insert(0, "segoe-var-semi".into());
        display_list.insert(0, "segoe-var-display".into());
        fonts.families.insert(FontFamily::Proportional, prop);
        fonts.families.insert(semi(), semi_list);
        fonts.families.insert(display(), display_list);
        return fonts;
    }

    let mut load = |file: &str, key: &str| -> bool {
        let Some(dir) = fonts_dir else { return false };
        match std::fs::read(dir.join(file)) {
            Ok(bytes) => {
                fonts
                    .font_data
                    .insert(key.into(), Arc::new(FontData::from_owned(bytes)));
                true
            }
            Err(_) => false,
        }
    };
    let regular = load("segoeui.ttf", "segoe");
    let semibold = load("seguisb.ttf", "segoe-semi");
    if regular {
        prop.insert(0, "segoe".into());
    }
    let mut semi_list = prop.clone();
    if semibold {
        semi_list.insert(0, "segoe-semi".into());
    }
    let display_list = semi_list.clone();
    fonts.families.insert(FontFamily::Proportional, prop);
    fonts.families.insert(semi(), semi_list);
    fonts.families.insert(display(), display_list);
    fonts
}

fn setup_style(ctx: &egui::Context) {
    ctx.set_theme(egui::ThemePreference::Dark);
    // Windows' own UI font when available: native look, no bundled font.
    let fonts_dir = std::env::var_os("SystemRoot").map(|w| PathBuf::from(w).join("Fonts"));
    ctx.set_fonts(build_fonts(fonts_dir.as_deref()));
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 4.0);
        s.spacing.scroll = egui::style::ScrollStyle::solid();
        s.visuals.panel_fill = ABYSS;
        s.visuals.window_fill = DEEP;
        s.visuals.extreme_bg_color = DEEP;
        s.visuals.hyperlink_color = SHALLOWS;
        s.visuals.selection.bg_fill = WATER;
        s.visuals.widgets.noninteractive.fg_stroke.color = FOAM;
        s.visuals.widgets.inactive.bg_fill = OUTLINE;
        s.visuals.widgets.hovered.bg_fill = MIST;
        s.visuals.widgets.active.bg_fill = MIST;
    });
    Motion::new(platform::reduced_motion()).apply_to_ctx(ctx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clean::tests::{
        dont_stop, leftover, leftover_setup, listing, rel, scanned, settle, setup, stop_after,
        tree, write,
    };
    use crate::scanner::Progress;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// The window's state without eframe: one internal drive at `root`
    /// holding `f`, ticked, as after a scan.
    fn app_with(dirs: KnownDirs, root: PathBuf, f: Finding) -> MopperApp {
        let (mut app, _events) = bare_app(dirs);
        app.drives.push(DriveState {
            info: test_drive(&root),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(0.0),
            denied: vec![],
        });
        let drive = app.drive_of(&f);
        app.order[f.group as usize].push(0);
        app.checked.push(true);
        app.outcome.push(None);
        app.finding_drive.push(drive);
        app.findings.push(f);
        app
    }

    /// The window's state with no drives yet, and the sender the scanner
    /// thread would use.
    fn bare_app(dirs: KnownDirs) -> (MopperApp, std::sync::mpsc::Sender<ScanEvent>) {
        let (events_tx, events) = std::sync::mpsc::channel();
        let (commands, _commands_rx) = std::sync::mpsc::channel();
        let scan = Scan {
            events,
            commands,
            cancel: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Progress::default()),
        };
        (MopperApp::with(scan, dirs), events_tx)
    }

    fn test_drive(root: &std::path::Path) -> Drive {
        Drive {
            root: root.into(),
            label: "Test".into(),
            kind: DriveKind::Internal,
            total: 1 << 30,
            free: 1 << 20,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        }
    }

    /// AppData redirected to a share with no drive letter: the scanner says
    /// so before reading anything, and both layouts of the window show it
    /// next to the drives.
    #[test]
    fn the_window_names_folders_on_no_listed_drive() {
        let share = PathBuf::from(r"\\fileserver\profiles\zzq\AppData\Roaming");
        let dirs = KnownDirs {
            appdata: Some(share.clone()),
            local_appdata: Some(r"C:\Users\zzq\AppData\Local".into()),
            ..Default::default()
        };
        let (mut cx, rx) = crate::scanner::tests::ctx(dirs.clone());
        let drives = vec![test_drive(std::path::Path::new(r"C:\"))];
        crate::scanner::before_consent(&mut cx, &drives);
        let sent: Vec<ScanEvent> = rx.try_iter().collect();
        eprintln!(
            "UNLISTED: scanner sent {sent:?}; known folders it will read: {:?}",
            cx.dirs
        );
        let (mut app, tx) = bare_app(dirs);
        tx.send(ScanEvent::Drives(drives)).unwrap();
        sent.into_iter().for_each(|e| tx.send(e).unwrap());
        app.drain_events();
        let wide = painted(|ui| app.left_column(ui, &mut Clicks::default()));
        let narrow = painted(|ui| app.narrow_strip(ui, &mut Clicks::default()));
        eprintln!("UNLISTED: wide layout: {wide:?}");
        eprintln!("UNLISTED: narrow layout: {narrow:?}");
        assert!(cx.dirs.appdata.is_none(), "the share is never read");
        for t in [&wide, &narrow] {
            assert!(
                t.iter().any(|s| s == r"Not counted: AppData\Roaming"),
                "{t:?}"
            );
            assert!(
                t.iter()
                    .any(|s| s == r"It's at \\fileserver\profiles\zzq\AppData\Roaming."),
                "{t:?}"
            );
            assert!(
                t.iter()
                    .any(|s| s.starts_with("That isn't on any drive listed here")),
                "{t:?}"
            );
        }
        // Nothing to say when every known folder is on a listed drive.
        let (mut quiet, tx) = bare_app(KnownDirs::default());
        tx.send(ScanEvent::Drives(vec![test_drive(std::path::Path::new(
            r"C:\",
        ))]))
        .unwrap();
        quiet.drain_events();
        assert!(!painted(|ui| quiet.left_column(ui, &mut Clicks::default()))
            .iter()
            .any(|s| s.starts_with("Not counted")));
    }

    /// Every piece of text egui would paint for `draw`, in order.
    fn painted(draw: impl FnMut(&mut Ui)) -> Vec<String> {
        fn texts(s: &egui::Shape, out: &mut Vec<String>) {
            match s {
                egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
                _ => {}
            }
        }
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 1200.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, draw);
        // No renderer here to upload the font textures to.
        out.textures_delta.clear();
        let mut v = Vec::new();
        out.shapes.iter().for_each(|c| texts(&c.shape, &mut v));
        // Amounts use a no-break space (`amount`); tests compare plain text.
        v.into_iter().map(|t| sp(&t)).collect()
    }

    /// `s` with no-break spaces as plain spaces.
    pub(crate) fn sp(s: &str) -> String {
        s.replace('\u{a0}', " ")
    }

    /// The window's own path when the cleaner thread panics after its first
    /// deletion: the Clean click starts the real thread, the frame loop's
    /// join sees the panic, and the dock, row and receipt are painted by
    /// egui. They must say what was deleted, untick the row, and not offer
    /// to clean the stale numbers again.
    #[test]
    fn the_window_reports_a_cleaner_that_stopped_partway() {
        let (base, dirs, ex) = setup("ui-stop");
        for n in ["thumbcache_16.db", "thumbcache_32.db", "thumbcache_48.db"] {
            fs_write(&ex.join(n), 100);
        }
        let f = scanned(vec![ex.clone()]);
        let mut app = app_with(dirs, base.clone(), f);
        let before = painted(|ui| app.dock(ui, &mut Clicks::default()));
        stop_after(&ex, 1);
        app.start_cleaning();
        let start = Instant::now();
        while !matches!(&app.clean_state, CleanState::Running { handle, .. } if handle.as_ref().is_some_and(|h| h.is_finished()))
        {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "cleaner never finished"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        app.finish_cleaning();
        dont_stop(&ex);
        let on_disk = listing(&ex);
        let dock = painted(|ui| app.dock(ui, &mut Clicks::default()));
        let row = row_line(&app.findings[0], app.outcome[0].as_ref(), None);
        let receipt = painted(|ui| {
            what_happened(
                ui,
                0,
                app.outcome[0].as_ref().unwrap(),
                "C:",
                true,
                true,
                &mut Clicks::default(),
            )
        });
        let f = &app.findings[0];
        eprintln!(
            "UI STOP: build: {}; folder {}",
            if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            },
            rel(&ex)
        );
        eprintln!("UI STOP: dock before: {before:?}");
        eprintln!("UI STOP: dock after: {dock:?}");
        eprintln!(
            "UI STOP: row: {row:?}; ticked: {}; finding now {} B, {} file(s), seen {:?}",
            app.checked[0], f.bytes, f.files, f.seen
        );
        eprintln!("UI STOP: receipt: {receipt:?}");
        eprintln!("UI STOP: on disk {on_disk:?}");
        assert!(before.iter().any(|t| t == "Clean 300 B now"), "{before:?}");
        assert_eq!(on_disk.len(), 2);
        assert!(
            dock.iter().any(|t| t == "Cleaning stopped partway"),
            "{dock:?}"
        );
        assert!(
            dock.iter()
                .any(|t| t == "Before it stopped: deleted 100 B · Scan again to see what's left"),
            "{dock:?}"
        );
        assert!(
            dock.iter().any(|t| t == "Nothing selected"),
            "the stale row must not stay ticked: {dock:?}"
        );
        assert!(
            !dock.iter().any(|t| t == "Open Recycle Bin"),
            "permanent-only clean must not show Open Recycle Bin: {dock:?}"
        );
        assert!(!app.checked[0]);
        assert_eq!(sp(&row), "Stopped partway: 100 B deleted. Open for why.");
        assert_eq!((f.bytes, f.files, f.seen.len()), (200, 2, 2));
        assert!(
            f.seen.iter().all(|s| on_disk.iter().any(|d| d.0 == s.0)),
            "seen = what is still on disk"
        );
        assert!(
            receipt.iter().any(|t| t == "Cleaning stopped partway"),
            "{receipt:?}"
        );
        assert!(
            receipt
                .iter()
                .any(|t| t.starts_with("Cleaning stopped partway. Above is what Mopper logged")),
            "{receipt:?}"
        );
        assert!(
            !receipt.iter().any(|t| t.starts_with("Left, in use")),
            "nothing is claimed about what was left: {receipt:?}"
        );
        assert!(
            !receipt.iter().any(|t| t == "Open Recycle Bin"),
            "permanent-only receipt must not show Open Recycle Bin: {receipt:?}"
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Runs the window's own cleaner thread to the end, as the frame loop
    /// would.
    fn clean_now(app: &mut MopperApp) {
        app.apply(Clicks {
            clean: Some(CleanClick::Ask),
            ..Default::default()
        });
        app.apply(Clicks {
            clean: Some(CleanClick::Confirm),
            ..Default::default()
        });
        let start = Instant::now();
        while !matches!(&app.clean_state, CleanState::Running { handle, .. } if handle.as_ref().is_some_and(|h| h.is_finished()))
        {
            assert!(
                matches!(app.clean_state, CleanState::Running { .. }),
                "cleaning didn't start"
            );
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "cleaner never finished"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        app.finish_cleaning();
    }

    /// A leftover with saved games inside: kept unless you include them; the
    /// dock and receipt say what went to the Recycle Bin and that it frees
    /// space only once the Bin is emptied.
    #[test]
    fn the_window_recycles_a_leftover_and_keeps_or_includes_personal_data() {
        let (base, dirs, roaming) = leftover_setup("ui-leftover");
        let lo = roaming.join("Qzxvwkju");
        write(&lo.join("cache").join("c.bin"), 100);
        write(&lo.join("Saves").join("slot1.sav"), 40);
        write(&lo.join("top.cfg"), 10);
        settle();
        let saves = crate::model::PersonalData {
            label: "Saved progress".into(),
            path: lo.join("Saves"),
            bytes: 40,
        };
        let f = leftover(&lo, vec![saves]);
        let mut app = app_with(dirs, base.clone(), f);
        let kept = painted(|ui| app.dock(ui, &mut Clicks::default()));
        let row_kept = row_line(&app.findings[0], None, app.kept_label(0).as_deref());
        app.apply(Clicks {
            personal: Some((0, 0)),
            ..Default::default()
        });
        let included = painted(|ui| app.dock(ui, &mut Clicks::default()));
        app.apply(Clicks {
            clean: Some(CleanClick::Ask),
            ..Default::default()
        });
        let asking = painted(|ui| app.dock(ui, &mut Clicks::default()));
        app.apply(Clicks {
            clean: Some(CleanClick::Cancel),
            ..Default::default()
        });
        clean_now(&mut app);
        let dock = painted(|ui| app.dock(ui, &mut Clicks::default()));
        let row = row_line(
            &app.findings[0],
            app.outcome[0].as_ref(),
            app.kept_label(0).as_deref(),
        );
        let receipt = painted(|ui| {
            what_happened(
                ui,
                0,
                app.outcome[0].as_ref().unwrap(),
                "C:",
                true,
                true,
                &mut Clicks::default(),
            )
        });
        eprintln!("UI LEFTOVER: dock with saves kept {kept:?}; row {row_kept:?}");
        eprintln!("UI LEFTOVER: dock with saves included {included:?}; asking {asking:?}");
        eprintln!(
            "UI LEFTOVER: after: dock {dock:?}; row {row:?}; receipt {receipt:?}; folder now {:?}",
            tree(&lo)
        );
        assert!(kept.iter().any(|t| t == "Recycle 110 B"), "{kept:?}");
        assert_eq!(
            row_kept,
            "No installed app matched. Saved progress is kept."
        );
        assert!(
            included.iter().any(|t| t == "Recycle 150 B"),
            "{included:?}"
        );
        assert!(
            asking.iter().any(|t| t == "Recycle 150 B") && asking.iter().any(|t| t == "Cancel"),
            "{asking:?}"
        );
        assert!(
            asking
                .iter()
                .any(|t| t.starts_with("You can restore it from the Recycle Bin")),
            "{asking:?}"
        );
        assert!(
            dock.iter().any(|t| t == "Moved 150 B to the Recycle Bin"),
            "{dock:?}"
        );
        assert!(
            dock.iter()
                .any(|t| t.contains("empty the Bin to free the rest")),
            "{dock:?}"
        );
        assert!(dock.iter().any(|t| t == "Open Recycle Bin"), "{dock:?}");
        assert_eq!(sp(&row), "Cleaned: 150 B moved to the Recycle Bin.");
        assert!(
            receipt.iter().any(|t| t == "Recycled · 3 files"),
            "{receipt:?}"
        );
        assert!(
            receipt
                .iter()
                .any(|t| t.starts_with("Recycled files still take up space")),
            "{receipt:?}"
        );
        assert!(
            receipt.iter().any(|t| t == "Open Recycle Bin"),
            "{receipt:?}"
        );
        assert!(!lo.exists(), "everything went, as one folder");
        assert!(app.findings[0].personal.is_empty() && app.include_personal.is_empty());
        assert!(!app.checked[0]);
        std::fs::remove_dir_all(&base).unwrap();
    }

    static UNINSTALL_LISTED: AtomicBool = AtomicBool::new(true);
    static UNINSTALL_DECLINE: AtomicBool = AtomicBool::new(true);

    /// Windows as the uninstall flow sees it, without Windows: the prompt is
    /// declined while `UNINSTALL_DECLINE` is set, and the app is listed
    /// while `UNINSTALL_LISTED` is.
    const TEST_OS: uninstall::Os = uninstall::Os {
        start: |_| {
            if UNINSTALL_DECLINE.load(Ordering::SeqCst) {
                Err(platform::NotStarted::Declined)
            } else {
                Ok(None)
            }
        },
        listed: |_| UNINSTALL_LISTED.load(Ordering::SeqCst),
        apps: |_| vec![],
    };

    /// Moves the uninstall along as the frame loop does, until `done`.
    fn poll_until(app: &mut MopperApp, done: impl Fn(&Stage) -> bool) {
        let start = Instant::now();
        while !app.uninstall.as_ref().is_some_and(|j| done(&j.stage)) {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "the uninstall never moved on"
            );
            app.poll_uninstall();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A while ago, for a check that is due.
    fn due() -> Instant {
        Instant::now().checked_sub(Duration::from_secs(2)).unwrap()
    }

    /// The whole of decision 27 in the window: Uninstall asks under the app's
    /// row; a declined prompt changes nothing; once started, Mopper waits
    /// until Windows has stopped listing the app for a while, then lists
    /// what it left under App leftovers (unticked) and offers to recycle it
    /// in place, keeping your own files; Recycle cleans exactly those.
    #[test]
    fn uninstalling_an_app_waits_for_windows_then_offers_what_it_left() {
        let (base, dirs, roaming) = leftover_setup("ui-uninstall");
        let lo = roaming.join("ZzqPaint");
        write(&lo.join("settings.json"), 300);
        write(&lo.join("Saves").join("art.sav"), 700);
        write(&roaming.join("Unrelated").join("x"), 10);
        settle();
        let paint = InstalledApp {
            name: "ZzqPaint".into(),
            publisher: "ZzqLabs".into(),
            removable: true,
            entry: Some(platform::AppEntry {
                machine: false,
                key: "ZzqPaint".into(),
            }),
            ..Default::default()
        };
        let store = InstalledApp {
            name: "Zzq Notes".into(),
            source: AppSource::Store,
            removable: true,
            ..Default::default()
        };
        let hidden = InstalledApp {
            name: "Zzq Runtime".into(),
            removable: false,
            ..Default::default()
        };
        let (mut app, _events) = bare_app(dirs);
        app.drives.push(DriveState {
            info: test_drive(&base),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(0.0),
            denied: vec![],
        });
        (
            app.apps,
            app.apps_loaded,
            app.auto_done,
            app.scans_running,
            app.os,
        ) = (vec![paint.clone(), store, hidden], true, true, 0, TEST_OS);
        UNINSTALL_LISTED.store(true, Ordering::SeqCst);
        UNINSTALL_DECLINE.store(true, Ordering::SeqCst);

        let closed = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        app.apply(Clicks {
            apps_open: true,
            ..Default::default()
        });
        let list = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        let row = app.apps_view.iter().position(|r| r.app == paint).unwrap();
        app.apply(Clicks {
            uninstall_ask: Some(row),
            ..Default::default()
        });
        let asking = painted(|ui| app.apps_block(ui, &mut Clicks::default()));

        // Declined at Windows' prompt: nothing changed, and it can be asked again.
        app.apply(Clicks {
            uninstall_go: true,
            ..Default::default()
        });
        poll_until(&mut app, |s| matches!(s, Stage::Note { .. }));
        let declined = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        app.apply(Clicks {
            uninstall_close: true,
            ..Default::default()
        });
        assert!(app.uninstall.is_none());

        UNINSTALL_DECLINE.store(false, Ordering::SeqCst);
        app.apply(Clicks {
            uninstall_ask: Some(row),
            ..Default::default()
        });
        app.apply(Clicks {
            uninstall_go: true,
            ..Default::default()
        });
        poll_until(&mut app, |s| matches!(s, Stage::Waiting { .. }));
        assert!(!app.can_scan_again(), "no rescan while an uninstaller runs");
        let waiting = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        let stage = |app: &mut MopperApp, st: Stage| app.uninstall.as_mut().unwrap().stage = st;
        // Still listed: it waits.
        stage(
            &mut app,
            Stage::Waiting {
                checked: due(),
                gone: None,
                process: None,
                started: Instant::now(),
                exited: None,
            },
        );
        app.poll_uninstall();
        assert!(matches!(
            app.uninstall.as_ref().unwrap().stage,
            Stage::Waiting { gone: None, .. }
        ));
        // Gone for a moment, then back (an installer rolling back): it waits on.
        UNINSTALL_LISTED.store(false, Ordering::SeqCst);
        stage(
            &mut app,
            Stage::Waiting {
                checked: due(),
                gone: None,
                process: None,
                started: Instant::now(),
                exited: None,
            },
        );
        app.poll_uninstall();
        assert!(
            matches!(
                app.uninstall.as_ref().unwrap().stage,
                Stage::Waiting { gone: Some(_), .. }
            ),
            "not yet: gone only a moment"
        );
        UNINSTALL_LISTED.store(true, Ordering::SeqCst);
        stage(
            &mut app,
            Stage::Waiting {
                checked: due(),
                gone: Some(due()),
                process: None,
                started: Instant::now(),
                exited: None,
            },
        );
        app.poll_uninstall();
        assert!(
            matches!(
                app.uninstall.as_ref().unwrap().stage,
                Stage::Waiting { gone: None, .. }
            ),
            "listed again: the wait starts over"
        );
        // Gone for longer than SETTLE: it looks.
        UNINSTALL_LISTED.store(false, Ordering::SeqCst);
        let long_ago = Instant::now()
            .checked_sub(SETTLE + Duration::from_secs(1))
            .unwrap();
        stage(
            &mut app,
            Stage::Waiting {
                checked: due(),
                gone: Some(long_ago),
                process: None,
                started: Instant::now(),
                exited: None,
            },
        );
        app.poll_uninstall();
        assert!(matches!(
            app.uninstall.as_ref().unwrap().stage,
            Stage::Looking(_)
        ));
        poll_until(&mut app, |s| matches!(s, Stage::Found { .. }));
        let found = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        let Some(Stage::Found { rows, .. }) = app.uninstall.as_ref().map(|j| &j.stage) else {
            unreachable!()
        };
        let rows = rows.clone();
        assert_eq!(rows.len(), 1);
        let i = rows[0];
        assert_eq!(app.findings[i].paths, vec![lo.clone()]);
        assert!(
            app.order[Group::Leftovers as usize].contains(&i),
            "listed under App leftovers too"
        );
        assert!(
            !app.checked[i],
            "possible leftovers are never pre-ticked (decision 9)"
        );
        assert!(app.can_scan_again());

        app.apply(Clicks {
            uninstall_clean: true,
            ..Default::default()
        });
        let start = Instant::now();
        while !matches!(&app.clean_state, CleanState::Running { handle, .. } if handle.as_ref().is_some_and(|h| h.is_finished()))
        {
            assert!(
                matches!(app.clean_state, CleanState::Running { .. }),
                "cleaning didn't start"
            );
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "cleaner never finished"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        app.finish_cleaning();
        let after = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        let dock = painted(|ui| app.dock(ui, &mut Clicks::default()));
        for (what, t) in [
            ("closed", &closed),
            ("list", &list),
            ("asking", &asking),
            ("declined", &declined),
            ("waiting", &waiting),
            ("found", &found),
            ("after", &after),
            ("dock", &dock),
        ] {
            eprintln!(
                "{}",
                crate::clean::tests::rel_text(&format!("UI UNINSTALL {what}: {t:?}"))
            );
        }
        assert!(
            closed.iter().any(|t| t == "Installed apps · 2 apps"),
            "the hidden one isn't offered: {closed:?}"
        );
        assert!(
            list.iter().any(|t| t == "ZzqPaint")
                && list.iter().any(|t| t == "ZzqLabs")
                && list.iter().any(|t| t == "Uninstall"),
            "{list:?}"
        );
        assert!(
            list.iter().any(|t| t == "Open Installed apps"),
            "a Store app is uninstalled in Settings: {list:?}"
        );
        assert!(list.iter().any(|t| t == "not measured"), "{list:?}");
        assert!(
            asking.iter().any(|t| t == "Uninstall ZzqPaint")
                && asking.iter().any(|t| t == "Cancel"),
            "{asking:?}"
        );
        assert!(
            asking
                .iter()
                .any(|t| t.starts_with("Mopper starts the uninstaller that came with ZzqPaint")),
            "{asking:?}"
        );
        assert!(declined.iter().any(|t| t == "You said no to Windows' prompt, so ZzqPaint wasn't uninstalled. Nothing changed."), "{declined:?}");
        assert!(
            waiting
                .iter()
                .any(|t| t == "Waiting for ZzqPaint to be uninstalled.")
                && waiting.iter().any(|t| t == "Stop waiting"),
            "{waiting:?}"
        );
        assert!(
            found
                .iter()
                .any(|t| t == "ZzqPaint is uninstalled. It left 0.98 KB in 1 folder."),
            "{found:?}"
        );
        assert!(
            found
                .iter()
                .any(|t| sp(t) == format!("{} · 300 B · Saved progress kept, 700 B", lo.display())),
            "{found:?}"
        );
        assert!(
            found.iter().any(|t| t == "Recycle 300 B") && found.iter().any(|t| t == "Keep them"),
            "{found:?}"
        );
        assert!(
            found.iter().any(|t| t == "Uninstalled"),
            "its row says so: {found:?}"
        );
        assert_eq!(
            row_line(&app.findings[i], None, app.kept_label(i).as_deref()),
            "Left by ZzqPaint, which you uninstalled. Saved progress is kept."
        );
        assert!(
            opened_sentence(&app.findings[i], 700, Some("Saved progress"))
                .starts_with("ZzqPaint left this when you uninstalled it with Mopper.")
        );
        assert!(
            after
                .iter()
                .any(|t| t == "ZzqPaint is uninstalled. Moved 300 B to the Recycle Bin."),
            "{after:?}"
        );
        assert!(
            after.iter().any(|t| sp(t)
                == format!(
                    "{} · recycled 300 B · Saved progress kept, 700 B",
                    lo.display()
                )),
            "{after:?}"
        );
        assert!(after.iter().any(|t| t == "Open Recycle Bin"), "{after:?}");
        assert!(
            !after.iter().any(|t| t.starts_with("Recycle ")),
            "nothing left to offer: {after:?}"
        );
        assert!(
            dock.iter().any(|t| t == "Moved 300 B to the Recycle Bin"),
            "{dock:?}"
        );
        assert!(dock.iter().any(|t| t == "Open Recycle Bin"), "{dock:?}");
        assert!(
            !lo.join("settings.json").exists() && lo.join("Saves").join("art.sav").exists(),
            "your saves stay"
        );
        assert!(roaming.join("Unrelated").join("x").exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn installed_apps_search_filters_name_and_publisher_and_bypasses_row_cap() {
        let (mut app, _events) = bare_app(KnownDirs::default());
        app.apps_loaded = true;
        app.auto_done = true;
        app.scans_running = 0;
        app.apps_open = true;
        let mk = |name: &str, publisher: &str, size: Option<u64>| {
            AppRow::new(
                InstalledApp {
                    name: name.into(),
                    publisher: publisher.into(),
                    removable: true,
                    ..Default::default()
                },
                size.map(|b| (b, false)),
                &KnownDirs::default(),
                &[],
            )
        };
        // 13 measured apps so the unmeasured ones sit past APPS_SHOWN (12).
        for i in 0..13 {
            app.apps_view.push(mk(
                &format!("Measured App {i:02}"),
                "Contoso Ltd",
                Some((20 - i as u64) * 1024 * 1024),
            ));
        }
        app.apps_view.push(mk(
            "Zoom Workplace",
            "Zoom Communications, Inc.",
            Some(412 * 1024 * 1024),
        ));
        app.apps_view
            .push(mk("Zoom Outlook Plugin", "Zoom Communications, Inc.", None));
        app.apps_view.push(mk("Alpha Notes", "Acme Software", None));
        let snapshot_names: Vec<String> =
            app.apps_view.iter().map(|r| r.app.name.clone()).collect();

        // Default view caps at APPS_SHOWN (12) and shows toolbar controls.
        let v = app.visible_apps();
        assert!(!v.filtering);
        assert_eq!(v.rows.len(), APPS_SHOWN);
        let initial = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        assert!(
            initial.iter().any(|t| t == "Largest")
                && initial.iter().any(|t| t == "Name A-Z")
                && initial.iter().any(|t| t == "Name Z-A"),
            "{initial:?}"
        );
        assert!(initial.iter().any(|t| t == "Show all 16"), "{initial:?}");
        assert!(
            !initial.iter().any(|t| t == "Clear"),
            "no Clear link when query is empty: {initial:?}"
        );

        // Case-insensitive search by name finds both measured and unmeasured apps past row 12.
        app.apply(Clicks {
            apps_query: Some("zOoM".into()),
            ..Default::default()
        });
        let v = app.visible_apps();
        assert!(v.filtering);
        assert_eq!((v.matches, v.total), (2, 16));
        let names: Vec<&str> = v
            .rows
            .iter()
            .map(|&k| app.apps_view[k].app.name.as_str())
            .collect();
        assert_eq!(names, vec!["Zoom Workplace", "Zoom Outlook Plugin"]);
        let filtered = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        assert!(filtered.iter().any(|t| t == "Clear"), "{filtered:?}");
        assert!(filtered.iter().any(|t| t == "2 of 16 apps"), "{filtered:?}");
        assert!(
            filtered.iter().any(|t| t == "Zoom Outlook Plugin")
                && filtered.iter().any(|t| t == "not measured"),
            "{filtered:?}"
        );
        assert!(
            !filtered.iter().any(|t| t.starts_with("Show all")),
            "row cap bypassed during search: {filtered:?}"
        );

        // Case-insensitive search by publisher finds unmeasured app past row 12.
        app.apply(Clicks {
            apps_query: Some("ACME".into()),
            ..Default::default()
        });
        let v = app.visible_apps();
        assert_eq!(v.matches, 1);
        assert_eq!(app.apps_view[v.rows[0]].app.name, "Alpha Notes");

        // Zero matches shows empty state with Clear search link.
        app.apply(Clicks {
            apps_query: Some("no-such-program".into()),
            ..Default::default()
        });
        let empty = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        assert!(
            empty
                .iter()
                .any(|t| t == "No apps match \"no-such-program\""),
            "{empty:?}"
        );
        assert!(empty.iter().any(|t| t == "Clear search"), "{empty:?}");
        assert!(empty.iter().any(|t| t == "0 of 16 apps"), "{empty:?}");

        // Underlying apps_view snapshot was never mutated.
        let after_names: Vec<String> = app.apps_view.iter().map(|r| r.app.name.clone()).collect();
        assert_eq!(after_names, snapshot_names);
    }

    #[test]
    fn installed_apps_sort_order_and_index_stability_and_job_pinning() {
        let (mut app, _events) = bare_app(KnownDirs::default());
        app.apps_loaded = true;
        app.auto_done = true;
        app.scans_running = 0;
        app.apps_open = true;
        let mk = |name: &str, publisher: &str, size: Option<u64>| {
            AppRow::new(
                InstalledApp {
                    name: name.into(),
                    publisher: publisher.into(),
                    removable: true,
                    ..Default::default()
                },
                size.map(|b| (b, false)),
                &KnownDirs::default(),
                &[],
            )
        };
        // Stored in Largest order as app_rows() produces: measured desc, then unmeasured asc.
        app.apps_view = vec![
            mk("Delta Tool", "Delta Corp", Some(500 * 1024 * 1024)),
            mk("Beta App", "Beta Inc", Some(100 * 1024 * 1024)),
            mk("Alpha Unmeasured", "Alpha LLC", None),
            mk("Zulu Unmeasured", "Zulu LLC", None),
        ];
        let names = |a: &MopperApp| {
            a.visible_apps()
                .rows
                .into_iter()
                .map(|k| a.apps_view[k].app.name.clone())
                .collect::<Vec<_>>()
        };

        // Default: Largest (measured desc, unmeasured at bottom).
        assert_eq!(app.apps_sort, AppSort::Largest);
        assert_eq!(
            names(&app),
            vec![
                "Delta Tool",
                "Beta App",
                "Alpha Unmeasured",
                "Zulu Unmeasured"
            ]
        );

        // Name A-Z places unmeasured apps in alphabetical order instead of at the bottom.
        app.apply(Clicks {
            apps_sort: Some(AppSort::NameAsc),
            ..Default::default()
        });
        assert_eq!(
            names(&app),
            vec![
                "Alpha Unmeasured",
                "Beta App",
                "Delta Tool",
                "Zulu Unmeasured"
            ]
        );

        // Name Z-A reverses alphabetical order deterministically.
        app.apply(Clicks {
            apps_sort: Some(AppSort::NameDesc),
            ..Default::default()
        });
        assert_eq!(
            names(&app),
            vec![
                "Zulu Unmeasured",
                "Delta Tool",
                "Beta App",
                "Alpha Unmeasured"
            ]
        );

        // Index stability: filtering + sorting still maps Uninstall click to the exact app in apps_view.
        app.apply(Clicks {
            apps_query: Some("alpha".into()),
            ..Default::default()
        });
        let visible = app.visible_apps();
        assert_eq!(visible.rows, vec![2]);
        app.apply(Clicks {
            uninstall_ask: Some(visible.rows[0]),
            ..Default::default()
        });
        assert_eq!(
            app.uninstall.as_ref().map(|j| j.app.name.as_str()),
            Some("Alpha Unmeasured")
        );

        // Active-job pinning: changing query to a different app keeps the active uninstall row & panel visible.
        app.apply(Clicks {
            apps_query: Some("delta".into()),
            ..Default::default()
        });
        let visible = app.visible_apps();
        assert_eq!(visible.matches, 1);
        assert_eq!(visible.rows, vec![0, 2]);
        let pinned = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        assert!(pinned.iter().any(|t| t == "Delta Tool"), "{pinned:?}");
        assert!(pinned.iter().any(|t| t == "Alpha Unmeasured"), "{pinned:?}");
        assert!(
            pinned.iter().any(|t| t == "Uninstall Alpha Unmeasured"),
            "{pinned:?}"
        );

        // Even with zero matches, both the empty state and the active uninstall panel stay visible.
        app.apply(Clicks {
            apps_query: Some("nomatch".into()),
            ..Default::default()
        });
        let empty_pinned = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        assert!(
            empty_pinned
                .iter()
                .any(|t| t == "No apps match \"nomatch\""),
            "{empty_pinned:?}"
        );
        assert!(
            empty_pinned
                .iter()
                .any(|t| t == "Uninstall Alpha Unmeasured"),
            "{empty_pinned:?}"
        );

        // Closing the card resets search query and sort mode to defaults.
        app.apply(Clicks {
            apps_open: true,
            ..Default::default()
        });
        assert!(!app.apps_open);
        assert!(app.apps_query.is_empty());
        assert_eq!(app.apps_sort, AppSort::Largest);

        // Scan again also resets search query and sort mode.
        app.apps_open = true;
        app.apps_query = "beta".into();
        app.apps_sort = AppSort::NameAsc;
        app.apps_sizes_updated = true;
        app.uninstall = None;
        app.apply(Clicks {
            scan_again: true,
            ..Default::default()
        });
        assert!(!app.apps_open);
        assert!(app.apps_view.is_empty());
        assert!(app.apps_query.is_empty());
        assert_eq!(app.apps_sort, AppSort::Largest);
        assert!(!app.apps_sizes_updated);
    }

    #[test]
    fn installed_apps_elided_row_tooltips() {
        assert_eq!(app_row_tooltip("Short", "Pub", false, false), None);
        assert_eq!(
            app_row_tooltip(
                "Microsoft Visual C++ 2015-2022 Redistributable (x64)",
                "Microsoft",
                true,
                false
            ),
            Some("Microsoft Visual C++ 2015-2022 Redistributable (x64)".into())
        );
        assert_eq!(
            app_row_tooltip(
                "Teams",
                "Microsoft Store app · uninstalled in Settings",
                false,
                true
            ),
            Some("Teams\nMicrosoft Store app · uninstalled in Settings".into())
        );
        assert_eq!(
            app_row_tooltip("Very Long App Name", "Very Long Publisher Name", true, true),
            Some("Very Long App Name\nVery Long Publisher Name".into())
        );

        // Render an elided row and a short row in egui and verify hovering the
        // elided row paints the full unclipped name in the tooltip.
        let (mut app, _events) = bare_app(KnownDirs::default());
        app.apps_open = true;
        app.auto_done = true;
        app.scans_running = 0;
        let long_name = "Microsoft Visual C++ 2015-2022 Redistributable (x64) - 14.40.33810";
        let long_row = AppRow::new(
            InstalledApp {
                name: long_name.into(),
                publisher: "Microsoft Corporation".into(),
                removable: true,
                ..Default::default()
            },
            Some((48 * 1024 * 1024, false)),
            &app.dirs,
            &app.drives,
        );
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let hover_pos = Pos2::new(120.0, 24.0);
        let mut out = egui::FullOutput::default();
        for frame in 0..3 {
            out.textures_delta.clear();
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 200.0))),
                time: Some(frame as f64 * 1.0),
                events: vec![egui::Event::PointerMoved(hover_pos)],
                ..Default::default()
            };
            out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default()
                    .frame(Frame::NONE)
                    .show(ui, |ui| {
                        app.app_row(ui, 0, &long_row, true, &mut Clicks::default());
                    });
            });
        }
        out.textures_delta.clear();
        let texts: Vec<String> = placed(&out).into_iter().map(|p| p.text).collect();
        assert!(
            texts.iter().any(|t| t == long_name),
            "expected full name tooltip on hover: {texts:?}"
        );
    }

    #[test]
    fn installed_apps_measuring_vs_not_measured_labels() {
        let dirs = KnownDirs {
            program_files: Some(PathBuf::from(r"C:\Program Files")),
            ..Default::default()
        };
        let (mut app, _events) = bare_app(dirs);
        app.apps_open = true;
        app.apps_loaded = true;
        let mk_drive = |root: &str, kind: DriveKind, status: DriveStatus| DriveState {
            info: Drive {
                root: PathBuf::from(root),
                label: String::new(),
                kind,
                total: 500 * GB,
                free: 200 * GB,
                recycle_bin: 0,
                bus: None,
                hotplug: None,
            },
            tree: DirNode {
                name: root.into(),
                ..Default::default()
            },
            root_files: vec![],
            status,
            denied: vec![],
        };
        app.drives = vec![
            mk_drive(
                r"C:\",
                DriveKind::Internal,
                DriveStatus::Scanning(Instant::now()),
            ),
            mk_drive(r"D:\", DriveKind::Internal, DriveStatus::Queued),
            mk_drive(r"E:\", DriveKind::Removable, DriveStatus::NotScanned),
            mk_drive(r"F:\", DriveKind::Internal, DriveStatus::Done(1.0)),
        ];
        let mk = |name: &str, loc: Option<&str>, dirs: &KnownDirs, drives: &[DriveState]| {
            AppRow::new(
                InstalledApp {
                    name: name.into(),
                    publisher: "Pub".into(),
                    location: loc.map(PathBuf::from),
                    removable: true,
                    ..Default::default()
                },
                None,
                dirs,
                drives,
            )
        };
        // Scanning and Queued drives show "measuring…".
        app.apps_view = vec![
            mk(
                "Scanning App",
                Some(r"C:\Program Files\ScanningApp"),
                &app.dirs,
                &app.drives,
            ),
            mk(
                "Queued App",
                Some(r"D:\Games\QueuedApp"),
                &app.dirs,
                &app.drives,
            ),
        ];
        let pending = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        assert_eq!(
            pending
                .iter()
                .filter(|t| t.as_str() == "measuring…")
                .count(),
            2,
            "{pending:?}"
        );
        assert!(!pending.iter().any(|t| t == "not measured"), "{pending:?}");

        // Removable (NotScanned), Done (unmeasured), and no-location apps show "not measured".
        app.apps_view = vec![
            mk(
                "External App",
                Some(r"E:\Apps\ExtApp"),
                &app.dirs,
                &app.drives,
            ),
            mk(
                "Done Small App",
                Some(r"F:\Apps\SmallApp"),
                &app.dirs,
                &app.drives,
            ),
            mk("No Location App", None, &app.dirs, &app.drives),
        ];
        let done = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        assert_eq!(
            done.iter().filter(|t| t.as_str() == "not measured").count(),
            3,
            "{done:?}"
        );
        assert!(!done.iter().any(|t| t == "measuring…"), "{done:?}");
    }

    #[test]
    fn installed_apps_in_place_size_backfill_and_opt_in_sort() {
        let root = PathBuf::from("/c");
        let pf_dir = root.join("Program Files");
        let dirs = KnownDirs {
            program_files: Some(pf_dir.clone()),
            ..Default::default()
        };
        let (mut app, events) = bare_app(dirs);
        let alpha = InstalledApp {
            name: "Alpha Tool".into(),
            publisher: "Acme".into(),
            location: Some(pf_dir.join("Alpha Tool")),
            removable: true,
            ..Default::default()
        };
        let zeta = InstalledApp {
            name: "Zeta Studio".into(),
            publisher: "Zeta Corp".into(),
            location: Some(pf_dir.join("Zeta Studio")),
            removable: true,
            ..Default::default()
        };
        events
            .send(ScanEvent::Drives(vec![Drive {
                root: root.clone(),
                label: "Windows".into(),
                kind: DriveKind::Internal,
                total: 500 * GB,
                free: 200 * GB,
                recycle_bin: 0,
                bus: None,
                hotplug: None,
            }]))
            .unwrap();
        events
            .send(ScanEvent::InstalledApps(vec![alpha.clone(), zeta.clone()]))
            .unwrap();
        app.drain_events();

        // Open Installed apps while C: is still Queued: both show "measuring…",
        // ordered alphabetically since neither is measured yet.
        app.apply(Clicks {
            apps_open: true,
            ..Default::default()
        });
        assert!(app.apps_open);
        assert!(!app.apps_sizes_updated);
        let row_names = |a: &MopperApp| {
            a.visible_apps()
                .rows
                .into_iter()
                .map(|k| a.apps_view[k].app.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(row_names(&app), vec!["Alpha Tool", "Zeta Studio"]);
        let before = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        assert_eq!(
            before.iter().filter(|t| t.as_str() == "measuring…").count(),
            2,
            "{before:?}"
        );
        assert!(!before.iter().any(|t| t == "Sort by size"), "{before:?}");

        // Drive finishes scanning: Zeta Studio is much larger than Alpha Tool.
        let pf = DirNode {
            name: "Program Files".into(),
            bytes: 2 * GB + 50 * MB_,
            children: vec![
                DirNode {
                    name: "Alpha Tool".into(),
                    bytes: 50 * MB_,
                    unreadable: 1,
                    ..Default::default()
                },
                DirNode {
                    name: "Zeta Studio".into(),
                    bytes: 2 * GB,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        events
            .send(ScanEvent::DriveChild { drive: 0, node: pf })
            .unwrap();
        events
            .send(ScanEvent::DriveDone {
                drive: 0,
                seconds: 2.0,
                denied: vec![],
                files: 100,
                dirs: 10,
                bytes: 2 * GB + 50 * MB_,
                unreadable: 1,
            })
            .unwrap();
        app.drain_events();

        // Sizes filled in place without reordering rows (decision 12).
        assert!(app.apps_sizes_updated);
        assert_eq!(app.apps_view[0].size, Some((50 * MB_, true)));
        assert_eq!(app.apps_view[1].size, Some((2 * GB, false)));
        assert_eq!(
            row_names(&app),
            vec!["Alpha Tool", "Zeta Studio"],
            "rows must not jump on DriveDone"
        );
        let after = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        assert!(after.iter().any(|t| t == "Sort by size"), "{after:?}");
        assert!(
            after
                .iter()
                .any(|t| t.replace('\u{a0}', " ") == fmt_bytes(2 * GB + 50 * MB_)),
            "header total updated: {after:?}"
        );
        assert!(!after.iter().any(|t| t == "measuring…"), "{after:?}");

        // Clicking Sort by size re-sorts largest-first and clears the link.
        app.apply(Clicks {
            apps_sort_by_size: true,
            ..Default::default()
        });
        assert!(!app.apps_sizes_updated);
        assert_eq!(row_names(&app), vec!["Zeta Studio", "Alpha Tool"]);
        let sorted = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        assert!(!sorted.iter().any(|t| t == "Sort by size"), "{sorted:?}");

        // Retry as administrator adds 4 GB to Alpha Tool: backfills in place
        // without moving rows until Sort by size is clicked again.
        let jobs = vec![RetryJob {
            job: elevated::Job {
                path: pf_dir.join("Alpha Tool").join("Locked"),
                older_than: 0,
            },
            targets: vec![RetryTarget::Drive(0)],
        }];
        let measured = vec![elevated::Measured {
            bytes: 4 * GB,
            files: 10,
            newest: 0,
            unreadable: 0,
            listed: true,
        }];
        app.apply_retry(&jobs, &measured);
        assert!(app.apps_sizes_updated);
        assert_eq!(app.apps_view[1].size, Some((4 * GB + 50 * MB_, false)));
        assert_eq!(
            row_names(&app),
            vec!["Zeta Studio", "Alpha Tool"],
            "rows must not jump on apply_retry"
        );

        app.apply(Clicks {
            apps_sort_by_size: true,
            ..Default::default()
        });
        assert!(!app.apps_sizes_updated);
        assert_eq!(row_names(&app), vec!["Alpha Tool", "Zeta Studio"]);
    }

    #[test]
    fn visible_apps_cache_reuses_across_frames_and_invalidates_on_mutations() {
        let root_c = PathBuf::from(r"C:\");
        let root_d = PathBuf::from(r"D:\");
        let dirs = KnownDirs {
            program_files: Some(root_c.join("Program Files")),
            ..Default::default()
        };
        let (mut app, events) = bare_app(dirs);
        app.auto_done = true;
        app.scans_running = 0;

        // Populate InstalledApps BEFORE ScanEvent::Drives to verify late drive_idx refresh.
        let mut apps = Vec::new();
        for i in 0..15 {
            apps.push(InstalledApp {
                name: format!("App {:02}", 15 - i),
                publisher: if i % 2 == 0 {
                    "Alpha Corp".into()
                } else {
                    "Beta LLC".into()
                },
                location: Some(if i == 0 {
                    PathBuf::from(r"Z:\OtherDrive\FallbackApp")
                } else if i % 2 == 0 {
                    root_c.join("Program Files").join(format!("App{i:02}"))
                } else {
                    root_d.join("Games").join(format!("App{i:02}"))
                }),
                removable: true,
                ..Default::default()
            });
        }
        // Tie-breaking test pair: same case-insensitive name, distinct publishers.
        apps.push(InstalledApp {
            name: "SameName".into(),
            publisher: "Zeta Pub".into(),
            removable: true,
            ..Default::default()
        });
        apps.push(InstalledApp {
            name: "samename".into(),
            publisher: "Alpha Pub".into(),
            removable: true,
            ..Default::default()
        });
        events.send(ScanEvent::InstalledApps(apps)).unwrap();
        app.drain_events();

        // Open Installed apps while drives are still empty: drive_idx is None.
        app.apply(Clicks {
            apps_open: true,
            ..Default::default()
        });
        assert!(app.apps_view.iter().all(|r| r.drive_idx.is_none()));
        assert!(matches!(
            app.visible_apps_cached(),
            std::borrow::Cow::Borrowed(_)
        ));

        // Repeated draw() frames reuse the exact cached Vec<usize> without reallocation.
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let draw_once = |app: &mut MopperApp| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1180.0, 760.0))),
                    ..Default::default()
                },
                |ui| app.draw(ui),
            );
            out.textures_delta.clear();
        };
        draw_once(&mut app);
        let ptr_1 = app
            .visible_apps_cache
            .as_ref()
            .expect("cache populated")
            .visible
            .rows
            .as_ptr();
        draw_once(&mut app);
        let ptr_2 = app
            .visible_apps_cache
            .as_ref()
            .expect("cache populated")
            .visible
            .rows
            .as_ptr();
        assert_eq!(ptr_1, ptr_2, "steady-state frames must reuse cached rows");

        // ScanEvent::Drives populates drives, refreshes row.drive_idx (including drive 0 fallback),
        // and invalidates the cache.
        let mut d_c = test_drive(&root_c);
        d_c.kind = DriveKind::Internal;
        let mut d_d = test_drive(&root_d);
        d_d.kind = DriveKind::Removable;
        events.send(ScanEvent::Drives(vec![d_c, d_d])).unwrap();
        app.drain_events();
        assert!(
            app.visible_apps_cache.is_none(),
            "ScanEvent::Drives must invalidate visible_apps_cache"
        );
        let fallback_row = app
            .apps_view
            .iter()
            .find(|r| r.app.name == "App 15")
            .unwrap();
        assert_eq!(
            fallback_row.drive_idx,
            Some(0),
            "unmatched drive path must fall back to drive 0"
        );
        assert!(
            app.app_drive_pending(fallback_row),
            "C: is Queued so fallback row is pending"
        );
        let d_row = app
            .apps_view
            .iter()
            .find(|r| r.app.name == "App 14")
            .unwrap();
        assert_eq!(d_row.drive_idx, Some(1));
        assert!(
            !app.app_drive_pending(d_row),
            "D: is NotScanned so it is not pending"
        );

        // Invalidation on apps_all.
        app.apply(Clicks {
            apps_all: true,
            ..Default::default()
        });
        assert_eq!(app.visible_apps_cached().rows.len(), app.apps_view.len());

        // Invalidation on apps_sort (NameAsc & NameDesc) and tie-breaking by publisher_lower.
        app.apply(Clicks {
            apps_sort: Some(AppSort::NameAsc),
            ..Default::default()
        });
        let asc_same: Vec<&str> = app
            .visible_apps_cached()
            .rows
            .iter()
            .map(|&k| &app.apps_view[k])
            .filter(|r| r.name_lower == "samename")
            .map(|r| r.app.publisher.as_str())
            .collect();
        assert_eq!(asc_same, vec!["Alpha Pub", "Zeta Pub"]);

        app.apply(Clicks {
            apps_sort: Some(AppSort::NameDesc),
            ..Default::default()
        });
        let desc_same: Vec<&str> = app
            .visible_apps_cached()
            .rows
            .iter()
            .map(|&k| &app.apps_view[k])
            .filter(|r| r.name_lower == "samename")
            .map(|r| r.app.publisher.as_str())
            .collect();
        assert_eq!(desc_same, vec!["Zeta Pub", "Alpha Pub"]);

        // Invalidation on apps_query.
        app.apply(Clicks {
            apps_query: Some("ALPHA PUB".into()),
            ..Default::default()
        });
        assert_eq!(app.visible_apps_cached().matches, 1);

        // Invalidation on uninstall start & close.
        let target_row = app
            .apps_view
            .iter()
            .position(|r| r.app.name == "App 15")
            .unwrap();
        app.apply(Clicks {
            uninstall_ask: Some(target_row),
            ..Default::default()
        });
        assert_eq!(app.visible_apps_cached().job_row, Some(target_row));
        assert!(app.visible_apps_cached().rows.contains(&target_row));

        app.apply(Clicks {
            uninstall_close: true,
            ..Default::default()
        });
        assert_eq!(app.visible_apps_cached().job_row, None);

        // Invalidation on apps_view reorder via apps_sort_by_size.
        app.apps_view[target_row].size = Some((500 * MB_, false));
        app.apply(Clicks {
            apps_sort_by_size: true,
            ..Default::default()
        });
        assert_eq!(app.apps_view[0].app.name, "App 15");
        assert!(matches!(
            app.visible_apps_cached(),
            std::borrow::Cow::Borrowed(_)
        ));

        // Direct field mutation without draw() misses the cache cleanly and falls back.
        app.apps_query = "beta llc".into();
        let fallback = app.visible_apps_cached();
        assert!(matches!(fallback, std::borrow::Cow::Owned(_)));
        assert_eq!(fallback.matches, 7);
    }

    #[test]
    fn visible_apps_and_apps_block_cache_benchmark_400_apps() {
        let root_c = PathBuf::from(r"C:\");
        let root_d = PathBuf::from(r"D:\");
        let dirs = KnownDirs {
            program_files: Some(root_c.join("Program Files")),
            ..Default::default()
        };
        let (mut app, events) = bare_app(dirs);
        app.auto_done = true;
        app.scans_running = 0;

        let mut d_c = test_drive(&root_c);
        d_c.kind = DriveKind::Internal;
        let mut d_d = test_drive(&root_d);
        d_d.kind = DriveKind::Removable;
        events.send(ScanEvent::Drives(vec![d_c, d_d])).unwrap();

        let synthetic: Vec<InstalledApp> = (0..400)
            .map(|i| InstalledApp {
                name: format!("Synthetic App {:03} MixedCase", (i * 73) % 400),
                publisher: format!("Publisher {:02} Corp", i % 25),
                location: Some(if i % 2 == 0 {
                    root_c.join("Program Files").join(format!("App{i:03}"))
                } else {
                    root_d.join("Apps").join(format!("App{i:03}"))
                }),
                removable: true,
                ..Default::default()
            })
            .collect();
        events.send(ScanEvent::InstalledApps(synthetic)).unwrap();
        app.drain_events();

        app.apply(Clicks {
            apps_open: true,
            ..Default::default()
        });
        app.apply(Clicks {
            apps_sort: Some(AppSort::NameAsc),
            ..Default::default()
        });
        app.apply(Clicks {
            apps_all: true,
            ..Default::default()
        });

        let expected = app.compute_visible_apps();
        assert_eq!(expected.rows.len(), 400);

        // Measure repeated uncached recomputation + own_folder drive checks vs cached lookups.
        let iters = 200usize;
        let t_uncached = Instant::now();
        let mut uncached_checksum = 0usize;
        for _ in 0..iters {
            let v = app.compute_visible_apps();
            uncached_checksum = uncached_checksum.wrapping_add(v.rows[0]);
            let pending = app
                .apps_view
                .iter()
                .filter(|r| {
                    uninstall::own_folder(&r.app, &app.dirs)
                        .and_then(|own| app_drive_index(&app.drives, &own))
                        .and_then(|idx| app.drives.get(idx))
                        .is_some_and(|d| {
                            matches!(d.status, DriveStatus::Queued | DriveStatus::Scanning(_))
                        })
                })
                .count();
            uncached_checksum = uncached_checksum.wrapping_add(pending);
        }
        let uncached_dt = t_uncached.elapsed();

        let t_cached = Instant::now();
        let mut cached_checksum = 0usize;
        for _ in 0..iters {
            let v = app.visible_apps_cached();
            assert!(matches!(v, std::borrow::Cow::Borrowed(_)));
            cached_checksum = cached_checksum.wrapping_add(v.rows[0]);
            let pending = app
                .apps_view
                .iter()
                .filter(|r| app.app_drive_pending(r))
                .count();
            cached_checksum = cached_checksum.wrapping_add(pending);
        }
        let cached_dt = t_cached.elapsed();
        assert_eq!(uncached_checksum, cached_checksum);

        // Measure repeated apps_block frames with 400 apps.
        let t_frames = Instant::now();
        for _ in 0..20 {
            let texts = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
            assert!(texts.iter().any(|t| t == "Name A-Z"));
        }
        let frames_dt = t_frames.elapsed();
        eprintln!(
            "400-app bench ({iters} iters): uncached={uncached_dt:?}, cached={cached_dt:?}, 20 apps_block frames={frames_dt:?}"
        );
    }

    /// *Stop waiting* while Windows still lists the app ends the wait and
    /// says how to find its leftovers later.
    #[test]
    fn stop_waiting_leaves_the_app_as_it_is() {
        let (mut app, _events) = bare_app(KnownDirs::default());
        let a = InstalledApp {
            name: "Zzq".into(),
            removable: true,
            ..Default::default()
        };
        app.uninstall = Some(UninstallJob {
            app: a,
            stage: Stage::Waiting {
                checked: Instant::now(),
                gone: None,
                process: None,
                started: Instant::now(),
                exited: None,
            },
        });
        assert!(app.uninstall_busy() && !app.can_scan_again());
        app.apply(Clicks {
            uninstall_close: true,
            ..Default::default()
        });
        assert!(app.uninstall.is_some(), "Close isn't offered while waiting");
        app.apply(Clicks {
            uninstall_stop: true,
            ..Default::default()
        });
        let Some(Stage::Note { text: t, .. }) = app.uninstall.as_ref().map(|j| &j.stage) else {
            panic!("no note")
        };
        assert_eq!(t, "Stopped waiting while Windows still lists Zzq. If you uninstall it later, Scan again finds what it left.");
        assert!(!app.uninstall_busy());
    }

    /// When the tracked uninstaller process exits while Windows still lists
    /// the app, Mopper leaves `Stage::Waiting` after `SETTLE`, restores
    /// `can_scan_again()`, and re-enables row *Uninstall* links.
    #[test]
    fn exited_uninstaller_recovers_after_settle_and_unblocks_ui() {
        static LISTED: AtomicBool = AtomicBool::new(true);
        const OS: uninstall::Os = uninstall::Os {
            start: |_| Ok(None),
            listed: |_| LISTED.load(Ordering::SeqCst),
            apps: |_| vec![],
        };
        LISTED.store(true, Ordering::SeqCst);

        let (mut app, _events) = bare_app(KnownDirs::default());
        let paint = InstalledApp {
            name: "ZzqPaint".into(),
            publisher: "ZzqLabs".into(),
            removable: true,
            ..Default::default()
        };
        let other = InstalledApp {
            name: "ZzqNotes".into(),
            publisher: "ZzqLabs".into(),
            removable: true,
            ..Default::default()
        };
        (
            app.apps,
            app.apps_loaded,
            app.auto_done,
            app.scans_running,
            app.os,
        ) = (vec![paint.clone(), other.clone()], true, true, 0, OS);
        app.apply(Clicks {
            apps_open: true,
            ..Default::default()
        });

        let exited_flag = Arc::new(AtomicBool::new(false));
        app.uninstall = Some(UninstallJob {
            app: paint.clone(),
            stage: Stage::Waiting {
                checked: due(),
                gone: None,
                process: Some(platform::UninstallProcess::mock(exited_flag.clone())),
                started: Instant::now(),
                exited: None,
            },
        });
        assert!(app.uninstall_busy() && !app.can_scan_again());

        // Still running: stays in Waiting without recording an exit time.
        app.poll_uninstall();
        assert!(matches!(
            app.uninstall.as_ref().unwrap().stage,
            Stage::Waiting { exited: None, .. }
        ));
        assert!(app.uninstall_busy() && !app.can_scan_again());

        // Process exits while app is still listed: first tick records exit time, still waiting for SETTLE.
        exited_flag.store(true, Ordering::SeqCst);
        if let Stage::Waiting { checked, .. } = &mut app.uninstall.as_mut().unwrap().stage {
            *checked = due();
        }
        app.poll_uninstall();
        assert!(matches!(
            app.uninstall.as_ref().unwrap().stage,
            Stage::Waiting {
                exited: Some(_),
                ..
            }
        ));
        assert!(app.uninstall_busy());

        // Once SETTLE has elapsed after exit while still listed: transitions to non-blocking StillListed.
        let long_ago = Instant::now()
            .checked_sub(SETTLE + Duration::from_secs(1))
            .unwrap();
        if let Stage::Waiting {
            checked, exited, ..
        } = &mut app.uninstall.as_mut().unwrap().stage
        {
            *checked = due();
            *exited = Some(long_ago);
        }
        assert!(app.poll_uninstall().is_none());
        assert!(matches!(
            app.uninstall.as_ref().unwrap().stage,
            Stage::StillListed {
                checked_again: false
            }
        ));
        assert!(!app.uninstall_busy());
        assert!(
            app.can_scan_again(),
            "Scan again is restored after exit recovery"
        );

        let panel = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        assert!(
            panel
                .iter()
                .any(|t| t == "The uninstaller for ZzqPaint closed, but Windows still lists it."),
            "{panel:?}"
        );
        assert!(
            panel.iter().any(|t| t == "Check again") && panel.iter().any(|t| t == "Close"),
            "{panel:?}"
        );
        // Both rows' Uninstall links are available again.
        let other_row = app.apps_view.iter().position(|r| r.app == other).unwrap();
        app.apply(Clicks {
            uninstall_ask: Some(other_row),
            ..Default::default()
        });
        assert_eq!(
            app.uninstall.as_ref().map(|j| j.app.name.as_str()),
            Some("ZzqNotes")
        );
        assert!(matches!(app.uninstall.as_ref().unwrap().stage, Stage::Ask));
    }

    /// Clicking *Check again* in `Stage::StillListed` re-checks `listed`:
    /// if still listed it stays in `StillListed` with feedback, and once
    /// `listed` turns `false` it starts `Stage::Looking` and offers leftovers.
    #[test]
    fn check_again_after_stub_uninstaller_starts_looking_and_offers_leftovers() {
        static LISTED: AtomicBool = AtomicBool::new(true);
        const OS: uninstall::Os = uninstall::Os {
            start: |_| Ok(None),
            listed: |_| LISTED.load(Ordering::SeqCst),
            apps: |_| vec![],
        };
        LISTED.store(true, Ordering::SeqCst);

        let (base, dirs, roaming) = leftover_setup("ui-uninstall-check-again");
        let lo = roaming.join("ZzqStub");
        write(&lo.join("settings.json"), 400);
        settle();
        let stub = InstalledApp {
            name: "ZzqStub".into(),
            publisher: "ZzqLabs".into(),
            removable: true,
            entry: Some(platform::AppEntry {
                machine: false,
                key: "ZzqStub".into(),
            }),
            ..Default::default()
        };
        let (mut app, _events) = bare_app(dirs);
        app.drives.push(DriveState {
            info: test_drive(&base),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(0.0),
            denied: vec![],
        });
        (
            app.apps,
            app.apps_loaded,
            app.auto_done,
            app.scans_running,
            app.os,
        ) = (vec![stub.clone()], true, true, 0, OS);
        app.apply(Clicks {
            apps_open: true,
            ..Default::default()
        });
        app.uninstall = Some(UninstallJob {
            app: stub.clone(),
            stage: Stage::StillListed {
                checked_again: false,
            },
        });

        // Still listed: clicking Check again stays in StillListed and confirms it checked.
        app.apply(Clicks {
            uninstall_check: true,
            ..Default::default()
        });
        assert!(matches!(
            app.uninstall.as_ref().unwrap().stage,
            Stage::StillListed {
                checked_again: true
            }
        ));
        let rechecked = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        assert!(
            rechecked
                .iter()
                .any(|t| t.starts_with("Checked just now — Windows still lists ZzqStub.")),
            "{rechecked:?}"
        );

        // Stub's child uninstaller finishes and removes the registry entry.
        LISTED.store(false, Ordering::SeqCst);
        app.apply(Clicks {
            uninstall_check: true,
            ..Default::default()
        });
        assert!(matches!(
            app.uninstall.as_ref().unwrap().stage,
            Stage::Waiting { gone: Some(_), .. }
        ));
        // A rollback must reset the absence timer.
        LISTED.store(true, Ordering::SeqCst);
        if let Stage::Waiting { checked, .. } = &mut app.uninstall.as_mut().unwrap().stage {
            *checked = due();
        }
        app.poll_uninstall();
        assert!(matches!(
            app.uninstall.as_ref().unwrap().stage,
            Stage::Waiting { gone: None, .. }
        ));
        LISTED.store(false, Ordering::SeqCst);
        if let Stage::Waiting { checked, gone, .. } = &mut app.uninstall.as_mut().unwrap().stage {
            *checked = due();
            *gone = Some(due() - SETTLE);
        }
        app.poll_uninstall();
        assert!(matches!(
            app.uninstall.as_ref().unwrap().stage,
            Stage::Looking(_)
        ));
        poll_until(&mut app, |s| matches!(s, Stage::Found { .. }));
        let Some(Stage::Found { rows, .. }) = app.uninstall.as_ref().map(|j| &j.stage) else {
            unreachable!()
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(app.findings[rows[0]].paths, vec![lo.clone()]);
        assert!(app.apps_view[0].gone);
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// A null process handle falls back to 1-second registry polling with a
    /// reminder and manual *Stop waiting*; a tracked process open past 2
    /// minutes also shows a reminder while keeping *Stop waiting* available.
    #[test]
    fn null_process_handle_falls_back_to_registry_polling_and_stop_waiting() {
        static LISTED: AtomicBool = AtomicBool::new(true);
        const OS: uninstall::Os = uninstall::Os {
            start: |_| Ok(None),
            listed: |_| LISTED.load(Ordering::SeqCst),
            apps: |_| vec![],
        };
        LISTED.store(true, Ordering::SeqCst);

        let (mut app, _events) = bare_app(KnownDirs::default());
        let a = InstalledApp {
            name: "ZzqNoHandle".into(),
            removable: true,
            ..Default::default()
        };
        (
            app.apps,
            app.apps_loaded,
            app.auto_done,
            app.scans_running,
            app.os,
        ) = (vec![a.clone()], true, true, 0, OS);
        app.apply(Clicks {
            apps_open: true,
            ..Default::default()
        });
        app.apply(Clicks {
            uninstall_ask: Some(0),
            ..Default::default()
        });
        app.apply(Clicks {
            uninstall_go: true,
            ..Default::default()
        });
        poll_until(&mut app, |s| matches!(s, Stage::Waiting { .. }));

        // Null handle: stays in Waiting across polls and shows the reminder copy.
        if let Stage::Waiting {
            checked, process, ..
        } = &mut app.uninstall.as_mut().unwrap().stage
        {
            assert!(process.is_none());
            *checked = due();
        }
        assert!(app.poll_uninstall().is_some());
        assert!(matches!(
            app.uninstall.as_ref().unwrap().stage,
            Stage::Waiting { exited: None, .. }
        ));
        let no_handle = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        assert!(
            no_handle
                .iter()
                .any(|t| t.contains("Windows didn't tell Mopper which process started")),
            "{no_handle:?}"
        );
        assert!(
            no_handle.iter().any(|t| t == "Stop waiting"),
            "{no_handle:?}"
        );

        // Manual Stop waiting works as before.
        app.apply(Clicks {
            uninstall_stop: true,
            ..Default::default()
        });
        assert!(matches!(
            app.uninstall.as_ref().unwrap().stage,
            Stage::Note { .. }
        ));
        assert!(!app.uninstall_busy());

        // Tracked process open past 2 minutes shows the reminder copy.
        let running = Arc::new(AtomicBool::new(false));
        let old = Instant::now()
            .checked_sub(WAIT_REMINDER + Duration::from_secs(5))
            .unwrap();
        app.uninstall = Some(UninstallJob {
            app: a,
            stage: Stage::Waiting {
                checked: Instant::now(),
                gone: None,
                process: Some(platform::UninstallProcess::mock(running)),
                started: old,
                exited: None,
            },
        });
        let long_wait = painted(|ui| app.apps_block(ui, &mut Clicks::default()));
        assert!(
            long_wait.iter().any(|t| t.starts_with("Still waiting.")),
            "{long_wait:?}"
        );
        assert!(
            long_wait.iter().any(|t| t == "Stop waiting"),
            "{long_wait:?}"
        );
    }

    /// A row a later build will clean (in this build, everything but the
    /// thumbnail cache until the owner confirms decision 25) can be ticked to
    /// preview it; the button names the disposition but stays off and says
    /// why, and a click on it does nothing.
    #[test]
    fn a_row_for_a_later_build_can_be_previewed_but_not_cleaned() {
        let (base, dirs, ex) = setup("ui-later");
        fs_write(&ex.join("thumbcache_32.db"), 100);
        let mut f = scanned(vec![ex.clone()]);
        f.rule = None; // cleaned by no rule this build turns on
        let mut app = app_with(dirs, base.clone(), f);
        let dock = painted(|ui| app.dock(ui, &mut Clicks::default()));
        app.apply(Clicks {
            clean: Some(CleanClick::Ask),
            ..Default::default()
        });
        app.start_cleaning();
        let receipt =
            painted(|ui| receipt(ui, &app.findings[0], 100, 0, false, &mut Clicks::default()));
        eprintln!("UI LATER: dock {dock:?}; receipt {receipt:?}");
        assert!(dock.iter().any(|t| t == "Free ~100 B now"), "{dock:?}");
        assert!(dock.iter().any(|t| t == LATER_SHORT), "{dock:?}");
        assert!(
            matches!(app.clean_state, CleanState::Idle),
            "nothing to clean, so nothing started"
        );
        assert!(
            receipt
                .iter()
                .any(|t| t == "Cleaning this comes in a later build."),
            "{receipt:?}"
        );
        assert!(ex.join("thumbcache_32.db").exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// A finding Mopper doesn't clean has no checkbox, can't be selected,
    /// and says why, with the Windows tool that can clean it.
    #[test]
    fn a_row_mopper_doesnt_clean_cant_be_selected_and_says_why() {
        let (base, mut dirs, _) = setup("ui-hold");
        let wintemp = base.join("Windows").join("Temp");
        write(&wintemp.join("old.log"), 10);
        dirs.windir = Some(base.join("Windows"));
        let mut f = crate::clean::tests::finding_for(vec![wintemp.clone()], "windows-temp");
        f.bytes = 10;
        let (mut app, tx) = bare_app(dirs);
        tx.send(ScanEvent::Drives(vec![test_drive(&base)])).unwrap();
        tx.send(ScanEvent::Finding(Box::new(f))).unwrap();
        app.drain_events();
        let ticked_at_start = app.checked[0];
        app.apply(Clicks {
            toggle_check: Some(0),
            ..Default::default()
        });
        let row = row_line(&app.findings[0], None, None);
        let opened = painted(|ui| app.opened(ui, 0, &mut Clicks::default()));
        let dock = painted(|ui| app.dock(ui, &mut Clicks::default()));
        eprintln!("{}", crate::clean::tests::rel_text(&format!("UI HOLD: ticked at start {ticked_at_start}, after a click {}; row {row:?}; opened {opened:?}; dock {dock:?}", app.checked[0])));
        assert!(!ticked_at_start && !app.checked[0]);
        assert_eq!(
            row,
            "Only an administrator can delete these files, so Mopper leaves them."
        );
        assert!(
            opened.iter().any(|t| t == crate::rules::ADMIN_ONLY),
            "{opened:?}"
        );
        assert!(
            opened.iter().any(|t| t == "Open Storage settings"),
            "{opened:?}"
        );
        assert!(dock.iter().any(|t| t == "Nothing selected"), "{dock:?}");
        std::fs::remove_dir_all(&base).unwrap();
    }

    fn fs_write(p: &std::path::Path, len: usize) {
        std::fs::write(p, vec![0u8; len]).unwrap();
    }

    // ------------------------------------------------------ layout tests --

    const GB: u64 = 1024 * 1024 * 1024;
    const MB_: u64 = 1024 * 1024;

    fn node(name: &str, bytes: u64) -> DirNode {
        DirNode {
            name: name.into(),
            bytes,
            files: 1000,
            ..Default::default()
        }
    }

    /// A full window: a big drive, other drives that wait or are done, long
    /// names, every kind of row, personal data, a row Mopper never cleans,
    /// lower bounds, and the widest amounts `fmt_bytes` writes.
    fn showcase() -> MopperApp {
        let (mut app, _events) = bare_app(KnownDirs::default());
        let c = PathBuf::from(r"C:\");
        let mut cd = test_drive(&c);
        cd.label = "Windows".into();
        (cd.total, cd.free, cd.recycle_bin) = (1_999_000_000_000, 123_456_789_012, 4_567_890_123);
        let mut tree = node(r"C:\", 1_700 * GB);
        tree.children = vec![
            node("Users", 999 * GB),
            node("Program Files (x86) and an unusually long folder name that must not push sizes away", 123 * GB),
            node("Windows", 45 * GB),
            node("ProgramData", 12 * GB + 900 * MB_),
            node("Windows.old", 27 * GB),
            node("$Recycle.Bin", 4 * GB),
        ];
        tree.children[0].children = vec![node("zzq", 998 * GB)];
        tree.unreadable = 3;
        tree.files = 9_876_543;
        app.drives.push(DriveState {
            info: cd,
            tree,
            root_files: vec![
                ("pagefile.sys".into(), 34 * GB),
                ("hiberfil.sys".into(), 12 * GB + 700 * MB_),
            ],
            status: DriveStatus::Done(62.3),
            denied: vec![],
        });
        let mut d = test_drive(std::path::Path::new(r"D:\"));
        (d.label, d.total, d.free) = (
            "Games and other big things".into(),
            4_000_000_000_000,
            3_999_000_000_000,
        );
        app.drives.push(DriveState {
            info: d,
            tree: node(r"D:\", 999 * GB),
            root_files: vec![],
            status: DriveStatus::Done(301.0),
            denied: vec![],
        });
        let mut e = test_drive(std::path::Path::new(r"E:\"));
        (e.label, e.kind) = ("A long USB drive label".into(), DriveKind::Removable);
        app.drives.push(DriveState {
            info: e,
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::NotScanned,
            denied: vec![],
        });
        let mut n = test_drive(std::path::Path::new(r"Z:\"));
        n.kind = DriveKind::Network;
        app.drives.push(DriveState {
            info: n,
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::NotScanned,
            denied: vec![],
        });

        let local = PathBuf::from(r"C:\Users\zzq\AppData\Local");
        let add = |app: &mut MopperApp, mut f: Finding, bytes: u64| {
            f.bytes = bytes;
            f.files = 12_345;
            f.consequence = crate::rules::by_id(f.rule.unwrap())
                .map(|r| r.consequence.to_string())
                .unwrap_or_default();
            let drive = app.drive_of(&f);
            app.checked.push(f.default_selected());
            app.outcome.push(None);
            app.finding_drive.push(drive);
            app.order[f.group as usize].push(app.findings.len());
            app.findings.push(f);
        };
        let ff = crate::clean::tests::finding_for;
        add(
            &mut app,
            ff(
                vec![local.join(r"Microsoft\Windows\Explorer")],
                "thumbnails",
            ),
            452 * MB_,
        );
        add(
            &mut app,
            ff(vec![local.join("Temp")], "user-temp"),
            999 * GB,
        );
        let mut chrome = ff(
            vec![local.join(r"Google\Chrome\User Data\Default\Cache")],
            "chromium",
        );
        chrome.unreadable = 2;
        add(&mut app, chrome, 99 * GB + 900 * MB_);
        add(
            &mut app,
            ff(vec![PathBuf::from(r"C:\Windows\Temp")], "windows-temp"),
            3 * GB,
        );
        add(
            &mut app,
            ff(vec![local.join("CrashDumps")], "crash-dumps"),
            999 * MB_,
        );
        let mut lo = ff(
            vec![PathBuf::from(
                r"C:\Users\zzq\AppData\Roaming\Zzq Very Long Application Name Corporation",
            )],
            "leftover",
        );
        lo.group = Group::Leftovers;
        lo.title = "Zzq Very Long Application Name Corporation Professional Edition 2026".into();
        lo.app = lo.title.clone();
        lo.confidence = Confidence::Possible;
        lo.personal = vec![
            PersonalData {
                label: "Saved games".into(),
                path: lo.paths[0].join("Saves"),
                bytes: 99 * GB,
            },
            PersonalData {
                label: "Documents".into(),
                path: lo.paths[0].join("Docs"),
                bytes: 999 * MB_,
            },
        ];
        add(&mut app, lo, 999 * GB);
        let mut lo2 = ff(vec![PathBuf::from(r"C:\ProgramData\Qzx")], "leftover");
        lo2.group = Group::Leftovers;
        lo2.title = "Qzx".into();
        add(&mut app, lo2, 1023);
        let long = "Zzq Very Long Application Name Corporation Professional Edition 2026";
        app.drives[0].tree.children[1].children = vec![node(long, 99 * GB + 900 * MB_)];
        let installed = |name: &str,
                         publisher: &str,
                         location: Option<PathBuf>,
                         source: AppSource| InstalledApp {
            name: name.into(),
            publisher: publisher.into(),
            location,
            source,
            removable: true,
            ..Default::default()
        };
        let x86 = PathBuf::from(
            r"C:\Program Files (x86) and an unusually long folder name that must not push sizes away",
        );
        app.apps = vec![
            installed(
                long,
                "Zzq Very Long Publisher Name Incorporated International",
                Some(x86.join(long)),
                AppSource::Programs,
            ),
            installed("Qzx Paint", "Qzx Labs", None, AppSource::Programs),
            installed("Zzq Notes", "Zzq", None, AppSource::Store),
        ];
        app.apps_loaded = true;
        app.auto_done = true;
        app.scans_running = 0;
        app.phase = "Scan complete".into();
        app
    }

    /// The showcase with *Installed apps* open and the first app being
    /// uninstalled, at `stage`.
    fn uninstall_showcase(stage: Stage) -> MopperApp {
        let mut a = showcase();
        a.apps_open = true;
        a.apps_view = a.app_rows();
        let app = a.apps_view[0].app.clone();
        if matches!(stage, Stage::Found { .. }) {
            a.apps_view[0].gone = true;
        }
        a.uninstall = Some(UninstallJob { app, stage });
        a
    }

    /// A receipt with something in every line.
    fn busy_receipt() -> Receipt {
        let mut r = Receipt {
            measured: 999 * GB,
            free_before: Some(1),
            free_after: Some(2),
            ..Default::default()
        };
        r.deleted
            .add_many("Cache".into(), 99 * GB + 900 * MB_, 99_999);
        r.recycled.add_many("old folder".into(), 999 * GB, 123_456);
        r.in_use.add("data_0".into(), 999 * MB_);
        r.denied.add("locked.bin".into(), 12 * MB_);
        r.changed.add("new.tmp".into(), 1023);
        r.no_bin.add("huge.iso".into(), 99 * GB);
        r.kept.add_many("Saves".into(), 99 * GB, 0);
        r.problems = vec!["Some folder was left: Windows didn't let Mopper open it (Access is denied. (os error 5)).".into()];
        r
    }

    /// The states the dock and rows can be in, each drawn at every size.
    fn layout_states(
        keep_alive: &mut Vec<std::sync::mpsc::Sender<()>>,
    ) -> Vec<(&'static str, MopperApp)> {
        let mut v = vec![("idle", showcase())];
        let mut a = showcase();
        a.checked
            .iter_mut()
            .zip(&a.findings)
            .for_each(|(c, f)| *c = f.selectable());
        a.clean_state = CleanState::Confirm;
        v.push(("confirm", a));
        let mut a = showcase();
        a.checked
            .iter_mut()
            .zip(&a.findings)
            .for_each(|(c, f)| *c = f.selectable());
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        keep_alive.push(tx);
        let h = std::thread::spawn(move || {
            let _ = rx.recv();
            CleanResult {
                outcomes: vec![],
                bin: None,
                stopped: false,
            }
        });
        let mut log = clean::Log::default();
        log.deleted
            .add_many("Cache".into(), 99 * GB + 900 * MB_, 12_345);
        log.recycled.add_many("OldApp".into(), 999 * GB, 54_321);
        a.clean_state = CleanState::Running {
            handle: Some(h),
            logs: vec![(1, Arc::new(Mutex::new(log)))],
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        };
        v.push(("cleaning running", a));
        let mut a = showcase();
        a.last_clean = Some(Cleaned {
            drive: 0,
            deleted: 99 * GB + 900 * MB_,
            recycled: 999 * GB,
            left: 12_345,
            problems: 12,
            refused: 3,
            first_issue: Some(2),
            stopped: false,
        });
        a.outcome[1] = Some(Ok(busy_receipt()));
        a.outcome[2] = Some(Err(CleanError::Refused(
            crate::clean::Refused::AppRunning {
                app: "Google Chrome".into(),
                exe: "chrome.exe".into(),
            },
        )));
        a.outcome[5] = Some(Ok(busy_receipt()));
        a.open_row = Some(1);
        v.push(("after cleaning", a));
        let mut a = showcase();
        a.last_clean = Some(Cleaned {
            drive: 0,
            deleted: 440 * MB_,
            refused: 1,
            ..Default::default()
        });
        a.outcome[2] = Some(Err(CleanError::Refused(
            crate::clean::Refused::AppRunning {
                app: "Google Chrome".into(),
                exe: "chrome.exe".into(),
            },
        )));
        a.open_row = Some(2);
        v.push(("refused row opened", a));
        let mut a = showcase();
        a.open_row = Some(5);
        a.open_kept = true;
        a.include_personal.insert((5, 1));
        v.push(("leftover opened", a));
        let mut a = showcase();
        a.last_clean = Some(Cleaned {
            drive: 0,
            deleted: 999 * GB,
            stopped: true,
            ..Default::default()
        });
        a.open_row = Some(3);
        v.push(("stopped, Windows temp opened", a));
        let mut a = showcase();
        a.checked
            .iter_mut()
            .zip(&a.findings)
            .for_each(|(c, f)| *c = f.selectable());
        a.last_clean = Some(Cleaned {
            drive: 0,
            deleted: 99 * GB + 900 * MB_,
            recycled: 999 * GB,
            stopped: true,
            ..Default::default()
        });
        v.push(("stopped with both amounts and wide selection", a));
        let mut a = showcase();
        a.drives[0].status = DriveStatus::Scanning(Instant::now());
        a.scans_running = 1;
        a.scan.progress.counters.files.store(9_876_543, Relaxed);
        a.pace_reason = || crate::pace::DISK;
        v.push(("scanning with disk pacing", a));
        let mut a = showcase();
        let mut f = test_drive(std::path::Path::new(r"F:\"));
        (f.label, f.total, f.free) = ("Media archive".into(), 2_000_000_000_000, 64 * GB);
        a.drives.push(DriveState {
            info: f,
            tree: node(r"F:\", 1_800 * GB),
            root_files: vec![],
            status: DriveStatus::Done(45.0),
            denied: vec![],
        });
        a.drives[2].status = DriveStatus::Done(12.0);
        a.drives[0].tree.children[0].children[0].children = vec![
            node("Downloads", 320 * GB),
            node("Videos", 240 * GB),
            node("Documents", 180 * GB),
            node("Pictures", 120 * GB),
            node("AppData", 95 * GB),
            node("Projects", 43 * GB),
        ];
        a.can_elevate = true;
        a.drives[0].denied = vec![PathBuf::from(r"C:\System Volume Information")];
        a.details_open = true;
        a.open_folder = vec!["Users".into(), "zzq".into()];
        v.push(("5 drives, details + nested folders open", a));
        let mut a = showcase();
        a.can_elevate = true;
        a.drives[0].denied = vec![PathBuf::from(r"C:\System Volume Information")];
        a.findings[3].denied = vec![PathBuf::from(r"C:\Windows\Temp\locked")];
        a.findings[3].unreadable = 1;
        a.open_row = Some(3);
        v.push(("retry offered, Windows temp opened", a));
        let mut a = showcase();
        a.retry_note = Some(format!("Measured 1,234 folders as administrator: {} more. Even then, Windows didn't let Mopper read 12 folders, so sizes marked ≥ may still be larger.", amount(999 * GB)));
        a.details_open = true;
        v.push(("after retrying, drive details open", a));
        let mut a = showcase();
        a.history.dir = Some(PathBuf::from(r"C:\Users\zzq\AppData\Local\Mopper"));
        v.push(("history off", a));
        v.push(("what grew open", grew_showcase()));
        let mut a = grew_showcase();
        a.history.state =
            history::Loaded::Unreadable("it was written by a newer Mopper, or it's damaged".into());
        a.can_elevate = true;
        a.drives[0].denied = vec![PathBuf::from(r"C:\Windows\Temp\locked")];
        v.push(("history unreadable warning", a));
        let mut a = showcase();
        a.apps_open = true;
        a.apps_view = a.app_rows();
        v.push(("installed apps open", a));
        let mut a = showcase();
        a.apps_open = true;
        a.apps_view = a.app_rows();
        a.apps_query = "zzq".into();
        a.apps_sort = AppSort::NameAsc;
        v.push(("installed apps filtered", a));
        let mut a = showcase();
        a.drives[0].status = DriveStatus::Scanning(Instant::now());
        a.apps_open = true;
        a.apps_view = a.app_rows();
        a.apps_query = "zzq".into();
        a.apps_sizes_updated = true;
        v.push(("installed apps measuring and sort by size", a));
        v.push(("uninstall asking", uninstall_showcase(Stage::Ask)));
        v.push((
            "uninstall waiting",
            uninstall_showcase(Stage::Waiting {
                checked: Instant::now(),
                gone: None,
                process: None,
                started: Instant::now(),
                exited: None,
            }),
        ));
        v.push((
            "uninstall still listed",
            uninstall_showcase(Stage::StillListed {
                checked_again: false,
            }),
        ));
        let found = || Stage::Found {
            rows: vec![5, 6],
            shared: vec![(
                PathBuf::from(
                    r"C:\Users\zzq\AppData\Roaming\Zzq Very Long Publisher Name Incorporated International",
                ),
                "Zzq Other App With A Very Long Name still uses it".into(),
            )],
            elsewhere: Some(PathBuf::from(
                r"D:\Games\Zzq Very Long Application Name Corporation Professional Edition 2026",
            )),
            stopped: false,
        };
        v.push(("uninstall found", uninstall_showcase(found())));
        let mut a = uninstall_showcase(found());
        a.outcome[5] = Some(Ok(busy_receipt()));
        a.outcome[6] = Some(Err(CleanError::Refused(
            crate::clean::Refused::RunningInside("zzq.exe".into()),
        )));
        v.push(("uninstall recycled", a));
        let mut a = showcase();
        a.scans_running = 1;
        a.auto_done = false;
        a.drives[0].status = DriveStatus::Scanning(Instant::now());
        a.phase = "Scanning C:".into();
        v.push(("scanning with stop", a));
        let mut a = showcase();
        a.clean_state = CleanState::Running {
            handle: Some(std::thread::spawn(|| CleanResult {
                outcomes: Vec::new(),
                bin: None,
                stopped: false,
            })),
            logs: Vec::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        };
        v.push(("cleaning with stop", a));
        let mut a = showcase();
        let (_rtx, rrx) = std::sync::mpsc::channel();
        a.retry = Some(RetryState {
            handle: Some(std::thread::spawn(|| Ok(2))),
            rx: rrx,
            jobs: Vec::new(),
            results: vec![None; 5],
            done: 2,
            cancel: elevated::RetryCancel::new(),
            cancelling: false,
        });
        v.push(("retrying as administrator", a));
        v
    }

    /// The showcase with history on and something on every line of *What
    /// grew*: the widest amounts, a long name, and a cleaning.
    fn grew_showcase() -> MopperApp {
        let mut a = showcase();
        a.clock = || 1_765_000_000;
        a.cal = history::utc_date;
        a.history.dir = Some(PathBuf::from(r"C:\Users\zzq\AppData\Local\Mopper"));
        a.history.state = history::Loaded::On(history::History::new(1_765_000_000 - 400 * 86_400));
        a.history.recorded_once = true;
        a.history.skipped = vec![history::Skipped {
            drive: 0,
            folders: vec!["Windows folder", "ProgramData"],
            findings: 1,
        }];
        let ch = |key: &str, label: &str, then: u64, now: u64, cleaned_from: Option<u64>| {
            history::Change {
                key: key.into(),
                label: label.into(),
                drive: 0,
                then,
                now,
                since: 1_765_000_000 - 380 * 86_400,
                cleaned_from,
            }
        };
        a.history.changes = vec![
            ch("used:C:", "Used space on C:", 999 * GB, 1_998 * GB, None),
            ch(
                "dir:appdata-roaming",
                "Apps' settings (AppData\\Roaming)",
                0,
                999 * GB,
                None,
            ),
            ch(
                "rule:user-temp",
                "Your temporary files",
                1023,
                99 * GB + 900 * MB_,
                Some(999 * GB),
            ),
        ];
        a.history.open = true;
        a.open_row = Some(1);
        a
    }

    struct Placed {
        text: String,
        rect: Rect,
        clip: Rect,
        elided: bool,
        rows: Vec<String>,
    }

    fn placed(out: &egui::FullOutput) -> Vec<Placed> {
        fn walk(s: &egui::Shape, clip: Rect, v: &mut Vec<Placed>) {
            match s {
                egui::Shape::Text(t) if !t.galley.text().trim().is_empty() => v.push(Placed {
                    text: t.galley.text().to_string(),
                    rect: t.visual_bounding_rect(),
                    clip,
                    elided: t.galley.elided,
                    rows: t
                        .galley
                        .rows
                        .iter()
                        .map(|r| r.glyphs.iter().map(|g| g.chr).collect())
                        .collect(),
                }),
                egui::Shape::Vec(list) => list.iter().for_each(|s| walk(s, clip, v)),
                _ => {}
            }
        }
        let mut v = Vec::new();
        out.shapes
            .iter()
            .for_each(|c| walk(&c.shape, c.clip_rect, &mut v));
        v
    }

    /// Whether `s` shows an amount ("452 MB", "≥ 1.2 GB", "1023 B").
    fn has_size(s: &str) -> bool {
        let c: Vec<char> = s.chars().collect();
        (1..c.len()).any(|i| {
            c[i - 1].is_ascii_digit()
                && (c[i] == ' ' || c[i] == '\u{a0}')
                && ["B", "KB", "MB", "GB", "TB"].iter().any(|u| {
                    let u: Vec<char> = u.chars().collect();
                    c.get(i + 1..i + 1 + u.len()) == Some(&u[..])
                        && !c.get(i + 1 + u.len()).is_some_and(|n| n.is_alphanumeric())
                })
        })
    }

    /// Every state drawn at window widths from the minimum (860) to 1920
    /// points, heights 560 and 900, at 100–200% display scaling: no amount
    /// is elided, cut by its panel or the window, or split across lines,
    /// and the header and dock texts fit their bar without overlapping.
    #[test]
    fn layout_never_cuts_an_amount_at_any_size_or_scaling() {
        let mut problems: Vec<String> = Vec::new();
        let (mut frames, mut sizes) = (0, 0);
        let mut tightest = (f32::MAX, String::new());
        let mut keep_alive = Vec::new();
        for (state, mut app) in layout_states(&mut keep_alive) {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            for ppp in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
                for w in [860.0f32, 960.0, 1099.0, 1100.0, 1280.0, 1536.0, 1920.0] {
                    for h in [560.0f32, 900.0] {
                        let mut input = egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(w, h))),
                            ..Default::default()
                        };
                        input
                            .viewports
                            .entry(egui::ViewportId::ROOT)
                            .or_default()
                            .native_pixels_per_point = Some(ppp);
                        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
                        out.textures_delta.clear();
                        // Settle: layout that depends on the last frame's sizes.
                        let mut out = ctx.run_ui(input, |ui| app.draw(ui));
                        out.textures_delta.clear();
                        frames += 1;
                        let at = format!("{state} at {w}x{h} pt, {:.0}%", ppp * 100.0);
                        let texts = placed(&out);
                        let header = |p: &Placed| p.clip.max.y <= 48.5;
                        let dock = |p: &Placed| p.clip.min.y >= h - 68.5;
                        for t in &texts {
                            let fixed = header(t) || dock(t);
                            if has_size(&t.text) {
                                sizes += 1;
                                if t.elided {
                                    problems.push(format!("{at}: amount elided: {:?}", t.text));
                                }
                                if t.rect.min.x < t.clip.min.x - 0.5
                                    || t.rect.max.x > t.clip.max.x + 0.5
                                    || t.rect.max.x > w + 0.5
                                {
                                    problems.push(format!(
                                        "{at}: amount cut at the side: {:?} at {:?} in {:?}",
                                        t.text, t.rect, t.clip
                                    ));
                                }
                                for pair in t.rows.windows(2) {
                                    let end = pair[0].trim_end();
                                    let next = pair[1].trim_start();
                                    let unit = ["B", "KB", "MB", "GB", "TB"].iter().any(|u| {
                                        next == *u
                                            || next.starts_with(&format!("{u} "))
                                            || next.starts_with(&format!("{u}."))
                                            || next.starts_with(&format!("{u},"))
                                    });
                                    if end.ends_with(|c: char| c.is_ascii_digit()) && unit {
                                        problems.push(format!(
                                            "{at}: amount split across lines: {:?}",
                                            t.text
                                        ));
                                    }
                                }
                                if t.clip.width() > 0.0 {
                                    tightest = tightest.clone().min_by_room(
                                        t.clip.max.x - t.rect.max.x,
                                        &format!("{at}: {:?}", t.text),
                                    );
                                }
                            }
                            if fixed
                                && !(t.clip.expand(0.5).contains_rect(t.rect)
                                    && t.rect.max.x <= w + 0.5)
                            {
                                problems.push(format!(
                                    "{at}: bar text doesn't fit: {:?} at {:?} in {:?}",
                                    t.text, t.rect, t.clip
                                ));
                            }
                        }
                        if app.can_scan_again()
                            && !texts.iter().any(|t| header(t) && t.text == "Scan again")
                        {
                            problems
                                .push(format!("{at}: Scan again missing from header while idle"));
                        }
                        for bar in [&header as &dyn Fn(&Placed) -> bool, &dock] {
                            let in_bar: Vec<&Placed> = texts.iter().filter(|t| bar(t)).collect();
                            for (i, a) in in_bar.iter().enumerate() {
                                for b in &in_bar[i + 1..] {
                                    if a.rect.shrink(0.5).intersects(b.rect.shrink(0.5)) {
                                        problems.push(format!(
                                            "{at}: {:?} overlaps {:?}",
                                            a.text, b.text
                                        ));
                                    }
                                }
                            }
                        }
                        // Narrow mode: check strip non-overlap and minimum visible checklist height.
                        if w < 1100.0 {
                            if let Some(list_clip) = texts
                                .iter()
                                .find(|t| t.text == "Caches & temporary files")
                                .map(|t| t.clip)
                            {
                                if list_clip.height() < 200.0 {
                                    problems.push(format!(
                                        "{at}: checklist height {:.1} pt < 200 pt",
                                        list_clip.height()
                                    ));
                                }
                                let strip_texts: Vec<&Placed> = texts
                                    .iter()
                                    .filter(|t| {
                                        !header(t)
                                            && !dock(t)
                                            && t.rect.min.y >= 48.0 - 0.5
                                            && t.rect.max.y <= list_clip.min.y + 0.5
                                            && t.clip.max.y <= list_clip.min.y + 16.0
                                    })
                                    .collect();
                                for (i, a) in strip_texts.iter().enumerate() {
                                    // Must not overlap the 44x68 mini tank at x=[16..60], y=[60..128].
                                    if a.rect.min.y < 128.0
                                        && a.rect.min.x < 60.0 - 0.5
                                        && a.clip.min.y < 70.0
                                    {
                                        problems.push(format!(
                                            "{at}: strip text overlaps mini tank: {:?} at {:?}",
                                            a.text, a.rect
                                        ));
                                    }
                                    for b in &strip_texts[i + 1..] {
                                        if a.rect.shrink(0.5).intersects(b.rect.shrink(0.5)) {
                                            problems.push(format!(
                                                "{at}: narrow_strip {:?} overlaps {:?}",
                                                a.text, b.text
                                            ));
                                        }
                                    }
                                }
                            } else {
                                problems
                                    .push(format!("{at}: checklist not visible in narrow mode"));
                            }
                        }
                    }
                }
            }
        }
        eprintln!("LAYOUT: {frames} frames, {sizes} amounts checked; least room beside an amount: {:.1} pt ({}); problems: {}", tightest.0, tightest.1, problems.len());
        for p in problems.iter().take(40) {
            eprintln!("LAYOUT PROBLEM: {p}");
        }
        assert!(problems.is_empty(), "{} layout problems", problems.len());
    }

    #[test]
    fn narrow_strip_header_and_dock_priority_dropping() {
        let ctx = egui::Context::default();
        setup_style(&ctx);

        // 1. fit_parts returns None when even the first part exceeds max_w,
        //    and fit_candidate falls back to compact amount-preserving phrasing.
        let mut checked_helpers = false;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(860.0, 560.0))),
                ..Default::default()
            },
            |ui| {
                let p = ui.painter();
                let parts = vec![
                    "A very long first clause that cannot fit".to_string(),
                    "second".into(),
                ];
                assert!(
                    fit_parts(p, &parts, 13.0, MIST, 40.0).is_none(),
                    "first part exceeding max_w must drop"
                );
                let warning = vec!["Can't be undone".to_string()];
                assert_eq!(
                    dock_detail(p, &warning, CAUTION, 40.0, true)
                        .unwrap()
                        .text(),
                    warning[0]
                );
                assert!(dock_detail(p, &warning, CAUTION, 40.0, false).is_none());
                let first_only = fit_parts(
                    p,
                    &["Short".into(), "a much longer second clause".into()],
                    13.0,
                    MIST,
                    80.0,
                )
                .expect("first part fits");
                assert_eq!(first_only.text(), "Short");
                let opts = vec![
                    "Freed 99.9 GB · recycled 999 GB on C:".into(),
                    "Freed 99.9 GB · recycled 999 GB".into(),
                    "99.9 GB · 999 GB".into(),
                ];
                let compact = fit_candidate(p, &opts, FontId::new(15.0, semi()), FOAM, 140.0);
                assert_eq!(compact.text(), "99.9 GB · 999 GB");
                checked_helpers = true;
            },
        );
        out.textures_delta.clear();
        assert!(checked_helpers);

        // 2. Header drops lower-priority pacing clause when room is tight and exposes full status on hover.
        let mut app = showcase();
        app.drives[0].status = DriveStatus::Scanning(Instant::now());
        app.scans_running = 1;
        app.scan.progress.counters.files.store(9_876_543, Relaxed);
        app.pace_reason = || crate::pace::DISK;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(640.0, 560.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();
        let texts = placed(&out);
        let status = texts
            .iter()
            .find(|t| t.clip.max.y <= 48.5 && t.text.starts_with("Scanning C:"))
            .expect("scanning status in header");
        assert!(
            !status.text.contains("going slower"),
            "pacing clause should drop whole when tight: {:?}",
            status.text
        );
        ctx.all_styles_mut(|s| s.interaction.tooltip_delay = 0.0);
        let mut hover_input = input;
        hover_input.time = Some(1.0);
        hover_input
            .events
            .push(egui::Event::PointerMoved(status.rect.center()));
        let mut out1 = ctx.run_ui(hover_input.clone(), |ui| app.draw(ui));
        out1.textures_delta.clear();
        hover_input.events.clear();
        hover_input.time = Some(2.0);
        let mut hover_out = ctx.run_ui(hover_input, |ui| app.draw(ui));
        hover_out.textures_delta.clear();
        let hover_texts = placed(&hover_out);
        assert!(
            hover_texts.iter().any(|t| t
                .text
                .contains("going slower while another app writes to disk")),
            "full status tooltip should appear on hover: {:?}",
            hover_texts.iter().map(|t| &t.text).collect::<Vec<_>>()
        );

        // 3. Dock drops lower-priority stopped-cleaning guidance whole at 860 px while preserving amounts.
        let mut stopped = showcase();
        stopped
            .checked
            .iter_mut()
            .zip(&stopped.findings)
            .for_each(|(c, f)| *c = f.selectable());
        stopped.last_clean = Some(Cleaned {
            drive: 0,
            deleted: 99 * GB + 900 * MB_,
            recycled: 999 * GB,
            stopped: true,
            ..Default::default()
        });
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(860.0, 560.0))),
                ..Default::default()
            },
            |ui| stopped.draw(ui),
        );
        out.textures_delta.clear();
        let dock_texts: Vec<String> = placed(&out)
            .into_iter()
            .filter(|t| t.clip.min.y >= 560.0 - 68.5)
            .map(|t| t.text)
            .collect();
        assert!(
            dock_texts.iter().any(|t| t == "Cleaning stopped partway"),
            "{dock_texts:?}"
        );
        assert!(
            dock_texts
                .iter()
                .any(|t| t.starts_with("Before it stopped: deleted")
                    && !t.contains("Scan again to see what's left")),
            "lower-priority stopped-cleaning guidance should drop whole at 860 px: {dock_texts:?}"
        );
    }

    fn run_layout_frame(
        ctx: &egui::Context,
        app: &mut MopperApp,
        size: Vec2,
        pointer: Option<Pos2>,
        time: f64,
    ) -> egui::FullOutput {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            time: Some(time),
            ..Default::default()
        };
        if let Some(pos) = pointer {
            input.events.push(egui::Event::PointerMoved(pos));
        }
        let mut out = ctx.run_ui(input, |ui| app.draw(ui));
        out.textures_delta.clear();
        out
    }

    #[test]
    fn header_clamps_status_and_shows_full_pacing_reason_on_hover() {
        let mut app = showcase();
        app.pace_reason = || crate::pace::DISK;
        app.drives[0].status = DriveStatus::Scanning(Instant::now() - Duration::from_secs(62));
        app.scan
            .progress
            .counters
            .files
            .store(938_255, Ordering::Relaxed);
        app.scans_running = 1;
        app.auto_done = false;

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let size = Vec2::new(860.0, 560.0);
        run_layout_frame(&ctx, &mut app, size, None, 0.0);
        let out = run_layout_frame(&ctx, &mut app, size, None, 0.1);
        let texts = placed(&out);
        let header: Vec<&Placed> = texts.iter().filter(|t| t.clip.max.y <= 48.5).collect();
        let title = header
            .iter()
            .find(|t| t.text == "Mopper")
            .expect("Mopper title");
        let pill = header
            .iter()
            .find(|t| t.text.starts_with("Cleans "))
            .expect("safety pill");
        let status = header
            .iter()
            .find(|t| t.text.starts_with("Scanning C:"))
            .expect("scan status");

        // Pill box starts 10px left of pill text.
        let pill_left = pill.rect.min.x - 10.0;
        assert!(
            status.rect.min.x >= title.rect.max.x + 24.0 - 0.5,
            "status {:?} too close to title {:?}",
            status.rect,
            title.rect
        );
        assert!(
            status.rect.max.x <= pill_left - 12.0 + 0.5,
            "status {:?} too close to pill left {}",
            status.rect,
            pill_left
        );

        // When space is too tight for the pacing suffix (e.g. wider system font metrics or narrower viewport),
        // the pacing part drops whole and hovering reveals the full untruncated status line.
        let full = "going slower while another app writes to disk";
        let tight = Vec2::new(620.0, 560.0);
        let ctx_tight = egui::Context::default();
        setup_style(&ctx_tight);
        ctx_tight.all_styles_mut(|s| s.interaction.tooltip_delay = 0.0);
        run_layout_frame(&ctx_tight, &mut app, tight, None, 0.0);
        let out_tight = run_layout_frame(&ctx_tight, &mut app, tight, None, 0.1);
        let header_tight: Vec<Placed> = placed(&out_tight)
            .into_iter()
            .filter(|t| t.clip.max.y <= 48.5)
            .collect();
        let title_t = header_tight
            .iter()
            .find(|t| t.text == "Mopper")
            .expect("Mopper title");
        let pill_t = header_tight
            .iter()
            .find(|t| t.text.starts_with("Cleans "))
            .expect("safety pill");
        let status_t = header_tight
            .iter()
            .find(|t| t.text.starts_with("Scanning C:"))
            .expect("scan status");
        assert!(
            status_t.rect.min.x >= title_t.rect.max.x + 24.0 - 0.5,
            "tight status {:?} overlaps title {:?}",
            status_t.rect,
            title_t.rect
        );
        assert!(
            status_t.rect.max.x <= pill_t.rect.min.x - 10.0 - 12.0 + 0.5,
            "tight status {:?} overlaps pill {:?}",
            status_t.rect,
            pill_t.rect
        );
        assert!(
            !status_t.text.contains(full),
            "pacing suffix should drop whole when tight, got {:?}",
            status_t.text
        );
        let hover_pos = status_t.rect.center();
        run_layout_frame(&ctx_tight, &mut app, tight, Some(hover_pos), 0.2);
        let hovered = run_layout_frame(&ctx_tight, &mut app, tight, None, 0.3);
        let hover_texts = placed(&hovered);
        assert!(
            hover_texts.iter().any(|t| t.text.contains(full)),
            "expected hover tooltip with full pacing reason, got: {:?}",
            hover_texts.iter().map(|t| &t.text).collect::<Vec<_>>()
        );

        // Also test Scan again active with many scanned drives so the extra-drive tail drops and shows on hover.
        let mut done_app = showcase();
        for letter in [
            r"F:\", r"G:\", r"H:\", r"I:\", r"J:\", r"K:\", r"L:\", r"M:\", r"N:\", r"O:\", r"P:\",
            r"Q:\", r"R:\", r"S:\", r"T:\", r"U:\",
        ] {
            let mut d = test_drive(std::path::Path::new(letter));
            d.free = 250 * GB;
            done_app.drives.push(DriveState {
                info: d,
                tree: node(letter, 100 * GB),
                root_files: vec![],
                status: DriveStatus::Done(12.0),
                denied: vec![],
            });
        }
        for d in &mut done_app.drives {
            d.status = DriveStatus::Done(62.0);
        }
        let ctx2 = egui::Context::default();
        setup_style(&ctx2);
        ctx2.all_styles_mut(|s| s.interaction.tooltip_delay = 0.0);
        run_layout_frame(&ctx2, &mut done_app, size, None, 0.0);
        let out2 = run_layout_frame(&ctx2, &mut done_app, size, None, 0.1);
        let header2: Vec<Placed> = placed(&out2)
            .into_iter()
            .filter(|t| t.clip.max.y <= 48.5)
            .collect();
        let title2 = header2
            .iter()
            .find(|t| t.text == "Mopper")
            .expect("Mopper title");
        let scan_again = header2
            .iter()
            .find(|t| t.text == "Scan again")
            .expect("Scan again link");
        let pill2 = header2
            .iter()
            .find(|t| t.text.starts_with("Cleans "))
            .expect("safety pill");
        let status2 = header2
            .iter()
            .find(|t| t.text.starts_with("C:"))
            .expect("done status");
        assert!(
            scan_again.rect.min.x >= title2.rect.max.x + 24.0 - 0.5,
            "Scan again {:?} overlaps title {:?}",
            scan_again.rect,
            title2.rect
        );
        assert!(
            status2.rect.min.x >= scan_again.rect.max.x + 16.0 - 0.5,
            "status {:?} overlaps Scan again {:?}",
            status2.rect,
            scan_again.rect
        );
        assert!(
            status2.rect.max.x <= pill2.rect.min.x - 10.0 - 12.0 + 0.5,
            "status {:?} overlaps pill {:?}",
            status2.rect,
            pill2.rect
        );
        assert!(
            !status2.text.contains("done"),
            "extra-drive tail should drop when it overflows 860px header, got {:?}",
            status2.text
        );
        let hover_pos2 = status2.rect.center();
        run_layout_frame(&ctx2, &mut done_app, size, Some(hover_pos2), 0.2);
        let hovered2 = run_layout_frame(&ctx2, &mut done_app, size, None, 0.3);
        let hover_texts2 = placed(&hovered2);
        assert!(
            hover_texts2.iter().any(|t| t.text.contains("U: done")),
            "expected hover tooltip with full extra-drive status, got: {:?}",
            hover_texts2.iter().map(|t| &t.text).collect::<Vec<_>>()
        );
    }

    #[test]
    fn narrow_strip_wraps_drive_chips_below_top_row_without_overlap() {
        let size = Vec2::new(860.0, 560.0);

        // 4 drives (showcase) and 10 drives (multi-row wrapping).
        for extra in [0usize, 6] {
            let mut app = showcase();
            for (k, letter) in [r"F:\", r"G:\", r"H:\", r"I:\", r"J:\", r"K:\"]
                .into_iter()
                .take(extra)
                .enumerate()
            {
                let mut d = test_drive(std::path::Path::new(letter));
                d.free = (120 + k as u64 * 50) * GB;
                app.drives.push(DriveState {
                    info: d,
                    tree: DirNode::default(),
                    root_files: vec![],
                    status: DriveStatus::NotScanned,
                    denied: vec![],
                });
            }
            let ctx = egui::Context::default();
            setup_style(&ctx);
            run_layout_frame(&ctx, &mut app, size, None, 0.0);
            let out = run_layout_frame(&ctx, &mut app, size, None, 0.1);
            let texts = placed(&out);

            let headline = texts
                .iter()
                .find(|t| t.text.ends_with(" free") && !t.text.starts_with("C:"))
                .expect("free-space headline");
            let details = texts
                .iter()
                .find(|t| t.text == "Drive details")
                .expect("Drive details link");
            assert!(
                headline.rect.max.x < details.rect.min.x,
                "headline {:?} overlaps details {:?}",
                headline.rect,
                details.rect
            );

            let expected_chips: Vec<String> = app
                .drives
                .iter()
                .enumerate()
                .map(|(i, dr)| {
                    if i == app.drive_sel {
                        format!("{} {} free", dr.letter(), amount(dr.info.free))
                    } else {
                        format!("{} {}", dr.letter(), amount(dr.info.free))
                    }
                })
                .collect();
            let chips: Vec<&Placed> = expected_chips
                .iter()
                .map(|label| {
                    texts
                        .iter()
                        .find(|t| t.text == *label)
                        .unwrap_or_else(|| panic!("missing drive chip {label:?}"))
                })
                .collect();

            for chip in &chips {
                assert!(!chip.elided, "drive chip elided: {:?}", chip.text);
                assert!(
                    chip.rect.min.y > headline.rect.max.y,
                    "chip {:?} should sit below top row {:?}",
                    chip.rect,
                    headline.rect
                );
                // CentralPanel inner bounds at 860px: left margin 16, right margin 6 => [16, 854] (838px wide).
                assert!(
                    chip.rect.min.x >= 16.0 - 0.5 && chip.rect.max.x <= 854.0 + 0.5,
                    "chip {:?} overflows 838px inner width: {:?}",
                    chip.text,
                    chip.rect
                );
            }
            for (i, a) in chips.iter().enumerate() {
                for b in &chips[i + 1..] {
                    assert!(
                        !a.rect.shrink(0.5).intersects(b.rect.shrink(0.5)),
                        "chips overlap: {:?} and {:?}",
                        a.text,
                        b.text
                    );
                }
            }
            if extra == 6 {
                let first_y = chips[0].rect.min.y;
                assert!(
                    chips.iter().any(|c| (c.rect.min.y - first_y).abs() > 10.0),
                    "10 drive chips should wrap onto multiple rows at 860px"
                );
            }
        }

        // Single drive: no chip row below the top row.
        let mut single = showcase();
        single.drives.truncate(1);
        let ctx = egui::Context::default();
        setup_style(&ctx);
        run_layout_frame(&ctx, &mut single, size, None, 0.0);
        let out = run_layout_frame(&ctx, &mut single, size, None, 0.1);
        let texts = placed(&out);
        let chip_label = format!("C: {} free", amount(single.drives[0].info.free));
        assert!(
            !texts.iter().any(|t| t.text == chip_label),
            "single-drive narrow strip should not render a drive chip row"
        );
    }

    #[test]
    fn dock_guards_primary_and_secondary_lines_at_minimum_width() {
        let size = Vec2::new(860.0, 560.0);

        let mut idle = showcase();
        idle.checked
            .iter_mut()
            .zip(&idle.findings)
            .for_each(|(c, f)| *c = f.selectable());

        let mut confirm = showcase();
        confirm
            .checked
            .iter_mut()
            .zip(&confirm.findings)
            .for_each(|(c, f)| *c = f.selectable());
        confirm.clean_state = CleanState::Confirm;

        let mut running = showcase();
        running
            .checked
            .iter_mut()
            .zip(&running.findings)
            .for_each(|(c, f)| *c = f.selectable());
        let log = Arc::new(Mutex::new(clean::Log::default()));
        {
            let mut l = log.lock().unwrap();
            l.deleted.bytes = 99 * GB + 900 * MB_;
            l.recycled.bytes = 999 * GB;
        }
        let handle = std::thread::spawn(|| CleanResult {
            outcomes: vec![],
            bin: None,
            stopped: false,
        });
        running.clean_state = CleanState::Running {
            handle: Some(handle),
            logs: vec![(0, log)],
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        };

        let mut post_clean = showcase();
        post_clean
            .checked
            .iter_mut()
            .zip(&post_clean.findings)
            .for_each(|(c, f)| *c = f.selectable());
        post_clean.last_clean = Some(Cleaned {
            drive: 0,
            deleted: 99 * GB + 900 * MB_,
            recycled: 999 * GB,
            left: 12_345,
            problems: 12,
            refused: 3,
            first_issue: Some(2),
            stopped: false,
        });

        for (name, mut app) in [
            ("idle", idle),
            ("confirm", confirm),
            ("running", running),
            ("post-clean", post_clean),
        ] {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            run_layout_frame(&ctx, &mut app, size, None, 0.0);
            let out = run_layout_frame(&ctx, &mut app, size, None, 0.1);
            let dock_texts: Vec<Placed> = placed(&out)
                .into_iter()
                .filter(|t| t.clip.min.y >= size.y - 68.5)
                .collect();

            // Identify right-side buttons vs left-side primary/secondary text.
            let button_left = dock_texts
                .iter()
                .filter_map(|t| {
                    if t.text == "Cancel" || t.text == "Scan again" {
                        Some(t.rect.min.x - 16.0)
                    } else if t.text.starts_with("Delete ")
                        || t.text.starts_with("Free ")
                        || t.text.starts_with("Clean ")
                        || t.text.starts_with("Recycle ")
                        || t.text == "Cleaning…"
                        || t.text == "Nothing selected"
                    {
                        Some(t.rect.min.x - 20.0)
                    } else {
                        None
                    }
                })
                .fold(f32::MAX, f32::min);
            assert!(
                button_left < f32::MAX,
                "{name}: no dock button found in {:?}",
                dock_texts.iter().map(|t| &t.text).collect::<Vec<_>>()
            );

            let left_texts: Vec<&Placed> =
                dock_texts.iter().filter(|t| t.rect.min.x < 30.0).collect();
            assert!(!left_texts.is_empty(), "{name}: missing left dock text");
            for t in &left_texts {
                assert!(!t.elided, "{name}: dock text elided: {:?}", t.text);
                assert!(
                    t.rect.max.x <= button_left - 16.0 + 0.5,
                    "{name}: {:?} ({:?}) encroaches within 16px of button at {}",
                    t.text,
                    t.rect,
                    button_left
                );
                assert!(
                    t.rect.min.y >= size.y - 68.5 && t.rect.max.y <= size.y + 0.5,
                    "{name}: {:?} overflows 68px dock vertically: {:?}",
                    t.text,
                    t.rect
                );
                for pair in t.rows.windows(2) {
                    let end = pair[0].trim_end();
                    let next = pair[1].trim_start();
                    let unit = ["B", "KB", "MB", "GB", "TB"].iter().any(|u| {
                        next == *u
                            || next.starts_with(&format!("{u} "))
                            || next.starts_with(&format!("{u}."))
                            || next.starts_with(&format!("{u},"))
                    });
                    assert!(
                        !(end.ends_with(|c: char| c.is_ascii_digit()) && unit),
                        "{name}: amount split across lines: {:?}",
                        t.text
                    );
                }
            }
            for (i, a) in left_texts.iter().enumerate() {
                for b in &left_texts[i + 1..] {
                    assert!(
                        !a.rect.shrink(0.5).intersects(b.rect.shrink(0.5)),
                        "{name}: dock lines overlap: {:?} and {:?}",
                        a.text,
                        b.text
                    );
                }
            }
            if let CleanState::Running { handle, .. } = &mut app.clean_state {
                if let Some(h) = handle.take() {
                    let _ = h.join();
                }
            }
        }

        // Tighter dock width: verifies drive suffix drops first and dual amounts wrap cleanly without cutting or overlapping.
        let mut tight_clean = showcase();
        tight_clean
            .checked
            .iter_mut()
            .zip(&tight_clean.findings)
            .for_each(|(c, f)| *c = f.selectable());
        tight_clean.last_clean = Some(Cleaned {
            drive: 0,
            deleted: 99 * GB + 900 * MB_,
            recycled: 999 * GB,
            left: 0,
            problems: 0,
            refused: 0,
            first_issue: None,
            stopped: false,
        });
        let tight_size = Vec2::new(620.0, 560.0);
        let ctx_t = egui::Context::default();
        setup_style(&ctx_t);
        run_layout_frame(&ctx_t, &mut tight_clean, tight_size, None, 0.0);
        let out_t = run_layout_frame(&ctx_t, &mut tight_clean, tight_size, None, 0.1);
        let dock_t: Vec<Placed> = placed(&out_t)
            .into_iter()
            .filter(|t| t.clip.min.y >= tight_size.y - 68.5)
            .collect();
        let scan_left = dock_t
            .iter()
            .find(|t| t.text == "Scan again")
            .expect("Scan again button")
            .rect
            .min
            .x
            - 16.0;
        let left_t: Vec<&Placed> = dock_t.iter().filter(|t| t.rect.min.x < 30.0).collect();
        let primary_t = left_t
            .iter()
            .find(|t| t.text.starts_with("Freed "))
            .expect("post-clean primary line");
        assert!(
            !primary_t.text.contains("on C:"),
            "low-priority drive suffix should drop before wrapping: {:?}",
            primary_t.text
        );
        assert!(
            primary_t.text.contains("recycled"),
            "both byte amounts must remain intact: {:?}",
            primary_t.text
        );
        for t in &left_t {
            assert!(!t.elided, "tight dock text elided: {:?}", t.text);
            assert!(
                t.rect.max.x <= scan_left - 16.0 + 0.5,
                "tight dock {:?} encroaches on Scan again at {}",
                t.text,
                scan_left
            );
        }
        for (i, a) in left_t.iter().enumerate() {
            for b in &left_t[i + 1..] {
                assert!(
                    !a.rect.shrink(0.5).intersects(b.rect.shrink(0.5)),
                    "tight dock lines overlap: {:?} and {:?}",
                    a.text,
                    b.text
                );
            }
        }

        // Wide layout at 1180x760 remains unchanged (uses left_column, not narrow_strip).
        let mut wide = showcase();
        let ctx = egui::Context::default();
        setup_style(&ctx);
        run_layout_frame(&ctx, &mut wide, Vec2::new(1180.0, 760.0), None, 0.0);
        let out = run_layout_frame(&ctx, &mut wide, Vec2::new(1180.0, 760.0), None, 0.1);
        let wide_texts = placed(&out);
        assert!(
            wide_texts
                .iter()
                .any(|t| t.text.starts_with("Largest on C:")),
            "wide layout should show left column"
        );
        assert!(
            !wide_texts.iter().any(|t| t.text == "Drive details"),
            "wide layout should not show narrow strip"
        );
    }

    trait MinByRoom {
        fn min_by_room(self, room: f32, what: &str) -> Self;
    }
    impl MinByRoom for (f32, String) {
        fn min_by_room(self, room: f32, what: &str) -> Self {
            if room < self.0 {
                (room, what.to_string())
            } else {
                self
            }
        }
    }

    // ------------------------------------------------ retry as administrator --

    fn measured(bytes: u64, files: u64, unreadable: u32) -> elevated::Measured {
        elevated::Measured {
            bytes,
            files,
            newest: 1,
            unreadable,
            listed: true,
        }
    }

    /// A folder even an administrator couldn't list.
    fn refused() -> elevated::Measured {
        elevated::Measured {
            unreadable: 1,
            listed: false,
            ..Default::default()
        }
    }

    /// Sizes measured as administrator land where they belong: a top-level
    /// folder the scan couldn't open, a big one directly inside a folder
    /// the tree has (its own entry), and a small one deeper down (counted
    /// as files of the nearest folder the tree has). A folder that even an
    /// administrator can't list stays marked as not read.
    #[test]
    fn a_folder_measured_as_administrator_adds_up_the_tree() {
        let root = std::env::temp_dir().join("zzq-drive");
        let mut tree = node("root", 100 * GB);
        tree.other_bytes = 10 * GB;
        tree.unreadable = 4;
        let mut windows = node("Windows", 90 * GB);
        (windows.other_bytes, windows.unreadable) = (10 * GB, 2);
        windows.children = vec![node("System32", 80 * GB)];
        let mut svi = node("System Volume Information", 0);
        (svi.files, svi.denied, svi.unreadable) = (0, true, 1);
        let mut recovery = node("Recovery", 0);
        (recovery.files, recovery.denied, recovery.unreadable) = (0, true, 1);
        tree.children = vec![windows, svi, recovery];
        add_measured(
            &mut tree,
            &root,
            &root.join("Recovery"),
            &measured(12 * GB, 40, 0),
        );
        add_measured(
            &mut tree,
            &root,
            &root.join("System Volume Information"),
            &refused(),
        );
        add_measured(
            &mut tree,
            &root,
            &root.join("Windows").join("Big"),
            &measured(5 * GB, 9, 1),
        );
        add_measured(
            &mut tree,
            &root,
            &root.join("Windows").join("Temp").join("X"),
            &measured(100 * 1024, 3, 0),
        );
        let w = tree.child("Windows").unwrap();
        let r = tree.child("Recovery").unwrap();
        let s = tree.child("System Volume Information").unwrap();
        eprintln!(
            "RETRY TREE: drive {} B, {} unreadable; Windows {} B ({:?}), files there {} B; Recovery {} B, still denied {}; SVI {} B, still denied {}",
            tree.bytes,
            tree.unreadable,
            w.bytes,
            w.children.iter().map(|c| (c.name.as_str(), c.bytes, c.unreadable)).collect::<Vec<_>>(),
            w.other_bytes,
            r.bytes,
            r.denied,
            s.bytes,
            s.denied
        );
        assert_eq!(tree.bytes, 117 * GB + 100 * 1024);
        assert_eq!(
            tree.unreadable, 2,
            "only what an administrator couldn't read either"
        );
        assert_eq!(
            tree.children
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["Windows", "Recovery", "System Volume Information"]
        );
        assert_eq!(
            (w.bytes, w.unreadable, w.other_bytes),
            (95 * GB + 100 * 1024, 1, 10 * GB + 100 * 1024)
        );
        assert_eq!(
            w.children
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["System32", "Big"]
        );
        assert_eq!(
            (r.bytes, r.other_bytes, r.files, r.unreadable, r.denied),
            (12 * GB, 12 * GB, 40, 0, false)
        );
        assert_eq!((s.bytes, s.files, s.unreadable, s.denied), (0, 0, 1, true));
        // Not on this drive: nothing changes.
        let before = tree.bytes;
        add_measured(
            &mut tree,
            &root.join("elsewhere"),
            &std::env::temp_dir().join("other"),
            &measured(GB, 1, 0),
        );
        assert_eq!(tree.bytes, before);
    }

    /// A drive with a folder Windows refused, a row Mopper never cleans and
    /// a row it cleans, each with a refused folder inside.
    fn retry_app() -> (MopperApp, PathBuf) {
        let root = std::env::temp_dir().join("zzq-retry-drive");
        let (mut app, _events) = bare_app(KnownDirs::default());
        let locked = root.join("Windows").join("Temp").join("locked");
        let mut tree = node("root", 10 * GB);
        (tree.other_bytes, tree.unreadable) = (10 * GB, 3);
        let refused_node = |name: &str| {
            let mut n = node(name, 0);
            (n.files, n.denied, n.unreadable) = (0, true, 1);
            n
        };
        tree.children = vec![
            refused_node("System Volume Information"),
            refused_node("Recovery"),
        ];
        let denied = vec![
            root.join("System Volume Information"),
            root.join("Recovery"),
            locked.clone(),
        ];
        app.drives.push(DriveState {
            info: test_drive(&root),
            tree,
            root_files: vec![],
            status: DriveStatus::Done(1.0),
            denied,
        });
        let ff = crate::clean::tests::finding_for;
        let mut wt = ff(vec![root.join("Windows").join("Temp")], "windows-temp");
        (wt.bytes, wt.unreadable, wt.denied) = (3 * GB, 1, vec![locked]);
        let mut ut = ff(vec![root.join("Users").join("Temp")], "user-temp");
        (ut.bytes, ut.unreadable, ut.denied) = (
            GB,
            1,
            vec![root.join("Users").join("Temp").join("installer")],
        );
        for f in [wt, ut] {
            let drive = app.drive_of(&f);
            app.checked.push(f.default_selected());
            app.outcome.push(None);
            app.finding_drive.push(drive);
            app.order[f.group as usize].push(app.findings.len());
            app.findings.push(f);
        }
        (app.scans_running, app.auto_done, app.can_elevate) = (0, true, true);
        (app, root)
    }

    /// As on a real PC: System Volume Information is SYSTEM's alone, so an
    /// administrator is refused it too.
    fn fake_allowed(
        jobs: &[elevated::Job],
        _cancel: &elevated::RetryCancel,
        on_one: &mut dyn FnMut(usize, elevated::Measured),
    ) -> Result<usize, elevated::Failure> {
        for (i, j) in jobs.iter().enumerate() {
            let m = match j.path.file_name().and_then(|n| n.to_str()) {
                Some("System Volume Information") => refused(),
                Some("Recovery") => measured(12 * GB, 40, 0),
                _ => measured(2 * GB, 7, 1),
            };
            on_one(i, m);
        }
        Ok(jobs.len())
    }

    fn fake_all_refused(
        jobs: &[elevated::Job],
        _cancel: &elevated::RetryCancel,
        on_one: &mut dyn FnMut(usize, elevated::Measured),
    ) -> Result<usize, elevated::Failure> {
        for i in 0..jobs.len() {
            on_one(i, refused());
        }
        Ok(jobs.len())
    }

    fn fake_declined(
        _: &[elevated::Job],
        _: &elevated::RetryCancel,
        _: &mut dyn FnMut(usize, elevated::Measured),
    ) -> Result<usize, elevated::Failure> {
        Err(elevated::Failure::Declined)
    }

    fn finish(app: &mut MopperApp) {
        let start = Instant::now();
        while app
            .retry
            .as_ref()
            .is_some_and(|r| r.handle.as_ref().is_some_and(|h| !h.is_finished()))
        {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "retry never finished"
            );
            app.drain_retry();
            std::thread::sleep(Duration::from_millis(5));
        }
        app.finish_retry();
    }

    #[test]
    fn retry_jobs_uses_app_clock_for_scope_cutoffs() {
        const DAY: u64 = 86_400;
        let (mut app, _) = retry_app();
        app.clock = || 20 * DAY;
        let jobs = app.retry_jobs();
        let expected = app.findings[0].scope.cutoff_at(20 * DAY);
        assert_eq!(
            expected,
            (20 - app.findings[0].scope.min_age_days as u64) * DAY
        );
        let finding_job = jobs
            .iter()
            .find(|j| j.targets == vec![RetryTarget::Finding(0)])
            .unwrap();
        assert_eq!(finding_job.job.older_than, expected);
        for j in jobs
            .iter()
            .filter(|j| j.targets == vec![RetryTarget::Drive(0)])
        {
            assert_eq!(j.job.older_than, 0);
        }
    }

    /// Decision 20 in the window: only refused folders are asked for (each
    /// once), declining changes nothing, nothing else runs meanwhile, and
    /// the drive and the row Mopper never cleans get the sizes, while the
    /// row Mopper cleans keeps the size it can clean.
    #[test]
    fn retry_as_administrator_measures_only_refused_folders() {
        let (mut app, root) = retry_app();
        let jobs: Vec<(PathBuf, Vec<RetryTarget>)> = app
            .retry_jobs()
            .into_iter()
            .map(|j| (j.job.path, j.targets))
            .collect();
        let largest =
            |app: &MopperApp| painted(|ui| app.largest(ui, &app.drives[0], &mut Clicks::default()));
        let offered = largest(&app);
        // The row counts only files older than its age limit, the drive
        // everything: the same folder is measured both ways.
        assert!(app.findings[0].scope.min_age_days > 0);
        let locked = root.join("Windows").join("Temp").join("locked");
        assert_eq!(
            jobs,
            vec![
                (
                    root.join("System Volume Information"),
                    vec![RetryTarget::Drive(0)]
                ),
                (root.join("Recovery"), vec![RetryTarget::Drive(0)]),
                (locked.clone(), vec![RetryTarget::Drive(0)]),
                (locked, vec![RetryTarget::Finding(0)]),
            ]
        );
        assert!(
            offered.iter().any(|t| t == "Retry as administrator"),
            "{offered:?}"
        );

        app.retry_fn = fake_declined;
        app.apply(Clicks {
            retry: true,
            ..Default::default()
        });
        finish(&mut app);
        let declined = app.retry_note.clone().unwrap();
        assert_eq!(
            (app.drives[0].tree.bytes, app.findings[0].bytes),
            (10 * GB, 3 * GB)
        );
        assert_eq!(declined, "Windows didn't get permission, so nothing was measured. Sizes marked ≥ are still at least that.");

        // Windows refuses every folder even to an administrator: nothing
        // changes but the note, and nothing is offered again.
        let mut none = retry_app().0;
        none.retry_fn = fake_all_refused;
        none.apply(Clicks {
            retry: true,
            ..Default::default()
        });
        finish(&mut none);
        let (t, f) = (&none.drives[0].tree, &none.findings[0]);
        assert_eq!(
            (t.bytes, t.unreadable, f.bytes, f.unreadable),
            (10 * GB, 3, 3 * GB, 1)
        );
        assert!(t.children.iter().all(|c| c.denied));
        assert_eq!(none.retry_note.as_deref(), Some("Even as administrator, Windows didn't let Mopper read 3 folders, so nothing more was measured."));
        assert!(!none.can_retry());

        for (what, busy) in [("a clean being confirmed", 0), ("a scan running", 1)] {
            let mut a = retry_app().0;
            if busy == 0 {
                a.clean_state = CleanState::Confirm;
            } else {
                a.scans_running = 1;
            }
            assert!(!a.can_retry(), "not offered with {what}");
        }

        app.retry_fn = fake_allowed;
        app.apply(Clicks {
            retry: true,
            ..Default::default()
        });
        let during = largest(&app);
        let (no_rescan, no_clean_ask) = (!app.can_scan_again(), {
            app.apply(Clicks {
                clean: Some(CleanClick::Ask),
                ..Default::default()
            });
            matches!(app.clean_state, CleanState::Idle)
        });
        finish(&mut app);
        let after = largest(&app);
        let (t, wt, ut) = (&app.drives[0].tree, &app.findings[0], &app.findings[1]);
        eprintln!("RETRY UI: offered {offered:?}");
        eprintln!("RETRY UI: declined: {declined}");
        eprintln!("RETRY UI: while measuring {during:?}");
        eprintln!("RETRY UI: after {after:?}");
        eprintln!("RETRY UI: drive {} B, {} unreadable; never-cleaned row {} B, {} unreadable; cleaned row {} B, {} unreadable", t.bytes, t.unreadable, wt.bytes, wt.unreadable, ut.bytes, ut.unreadable);
        assert!(
            during
                .iter()
                .any(|t| t.starts_with("Measuring as administrator · "))
                && during.iter().any(|t| t == "Cancel")
                && no_rescan
                && no_clean_ask,
            "{during:?}"
        );
        assert_eq!((t.bytes, t.unreadable), (24 * GB, 2));
        assert_eq!(
            t.child("Recovery").map(|s| (s.bytes, s.denied)),
            Some((12 * GB, false))
        );
        assert_eq!(
            t.child("System Volume Information")
                .map(|s| (s.bytes, s.denied)),
            Some((0, true))
        );
        assert_eq!(
            (wt.bytes, wt.files, wt.unreadable, wt.denied.len()),
            (5 * GB, 7, 1, 0)
        );
        assert_eq!(
            (ut.bytes, ut.unreadable, ut.denied.len()),
            (GB, 1, 1),
            "a row Mopper cleans keeps what it can clean"
        );
        let note = "Measured 2 folders as administrator: 14.0 GB more. Even then, Windows didn't let Mopper read 2 folders, so sizes marked ≥ may still be larger.";
        assert_eq!(app.retry_note.as_deref().map(sp), Some(note.to_string()));
        assert!(after.iter().any(|t| t == note), "{after:?}");
        assert!(
            !after.iter().any(|t| t == "Retry as administrator"),
            "nothing left to ask for"
        );
        assert!(
            after.iter().any(|t| t == "Recovery") && after.iter().any(|t| t == "12.0 GB"),
            "{after:?}"
        );
    }

    #[test]
    fn apply_retry_partial_skips_none_deduplicates_drive_paths_and_retains_denied() {
        let (mut app, root) = retry_app();
        let jobs = app.retry_jobs();
        let svi = root.join("System Volume Information");
        let recovery = root.join("Recovery");
        let locked = root.join("Windows").join("Temp").join("locked");
        assert_eq!(jobs.len(), 4);

        // 1. All-None results: nothing applied, all denied paths retained.
        let none_results = vec![None; jobs.len()];
        let note =
            app.apply_retry_partial(&jobs, &none_results, "Cancelled measuring as administrator");
        assert_eq!(
            note,
            "Cancelled measuring as administrator. Sizes marked ≥ are still at least that."
        );
        assert_eq!(
            app.drives[0].denied,
            vec![svi.clone(), recovery.clone(), locked.clone()]
        );
        assert_eq!(app.findings[0].denied, vec![locked.clone()]);
        assert_eq!(
            (app.drives[0].tree.bytes, app.findings[0].bytes),
            (10 * GB, 3 * GB)
        );

        // 2. Partial results where:
        //    - job 0 (SVI, Drive): None -> stays in drive.denied
        //    - job 1 (Recovery, Drive): Some(12 GB) -> applied and removed from drive.denied
        //    - job 2 (locked, Drive): None -> stays in drive.denied, still in drive_paths
        //    - job 3 (locked, Finding): Some(2 GB) -> applied to finding & removed from
        //      finding.denied, but NOT double-counted in `added` because `locked` is a drive job.
        let partial_results = vec![
            None,
            Some(measured(12 * GB, 40, 0)),
            None,
            Some(measured(2 * GB, 7, 1)),
        ];
        let note = app.apply_retry_partial(
            &jobs,
            &partial_results,
            "Cancelled measuring as administrator",
        );
        assert_eq!(
            sp(&note),
            "Cancelled measuring as administrator after 2 of 4 folders: added 12.0 GB from completed folders. Remaining sizes marked ≥ are still at least that."
        );
        assert_eq!(app.drives[0].denied, vec![svi.clone(), locked.clone()]);
        assert!(app.findings[0].denied.is_empty());
        assert_eq!(app.drives[0].tree.bytes, 22 * GB);
        assert_eq!(
            (
                app.findings[0].bytes,
                app.findings[0].files,
                app.findings[0].unreadable
            ),
            (5 * GB, 7, 1)
        );
        assert!(!app.apps_sizes_updated);

        // 3. Partial results where completed entries are only refused or deduplicated:
        //    `completed > 0` with `read == 0` uses the no-added status format.
        let (mut refused_app, _) = retry_app();
        let refused_jobs = refused_app.retry_jobs();
        let refused_partial = vec![Some(refused()), None, None, Some(measured(2 * GB, 7, 0))];
        let note = refused_app.apply_retry_partial(
            &refused_jobs,
            &refused_partial,
            "Measuring as administrator timed out",
        );
        assert_eq!(
            note,
            "Measuring as administrator timed out after 2 of 4 folders. Sizes marked ≥ are still at least that."
        );
        assert_eq!(refused_app.drives[0].denied, vec![recovery, locked]);
        assert!(refused_app.findings[0].denied.is_empty());
    }

    #[test]
    fn retry_jobs_deduplication_preserves_drive_first_order_and_distinct_cutoffs() {
        const DAY: u64 = 86_400;
        let root_a = std::env::temp_dir().join("zzq-retry-dedup-a");
        let root_b = std::env::temp_dir().join("zzq-retry-dedup-b");
        let (mut app, _events) = bare_app(KnownDirs::default());
        app.clock = || 30 * DAY;

        let shared_zero = root_a.join("SharedZero");
        let shared_aged = root_a.join("SharedAged");
        let drive_only = root_b.join("DriveOnly");
        let finding_only = root_a.join("FindingOnly");

        app.drives.push(DriveState {
            info: test_drive(&root_a),
            tree: node("root_a", 0),
            root_files: vec![],
            status: DriveStatus::Done(1.0),
            denied: vec![shared_zero.clone(), shared_aged.clone()],
        });
        app.drives.push(DriveState {
            info: test_drive(&root_b),
            tree: node("root_b", 0),
            root_files: vec![],
            status: DriveStatus::Done(1.0),
            denied: vec![shared_zero.clone(), drive_only.clone()],
        });

        let ff = crate::clean::tests::finding_for;
        // Held finding with min_age_days = 0 (same cutoff 0 as drives -> merges with shared_zero)
        let mut f_zero = ff(vec![root_a.clone()], "windows-temp");
        f_zero.scope.min_age_days = 0;
        f_zero.denied = vec![shared_zero.clone(), finding_only.clone()];

        // Held finding with min_age_days > 0 (distinct cutoff -> separate job for shared_aged)
        let mut f_aged_1 = ff(vec![root_a.clone()], "windows-temp");
        f_aged_1.scope.min_age_days = 7;
        f_aged_1.denied = vec![shared_aged.clone()];

        // Second held finding with the same 7-day cutoff -> merges with f_aged_1
        let mut f_aged_2 = ff(vec![root_a.clone()], "windows-temp");
        f_aged_2.scope.min_age_days = 7;
        f_aged_2.denied = vec![shared_aged.clone()];

        for f in [f_zero, f_aged_1, f_aged_2] {
            app.checked.push(false);
            app.outcome.push(None);
            app.finding_drive.push(0);
            app.order[f.group as usize].push(app.findings.len());
            app.findings.push(f);
        }

        let jobs = app.retry_jobs();
        let expected_cutoff = 23 * DAY;
        let summary: Vec<(PathBuf, u64, Vec<RetryTarget>)> = jobs
            .into_iter()
            .map(|j| (j.job.path, j.job.older_than, j.targets))
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    shared_zero,
                    0,
                    vec![
                        RetryTarget::Drive(0),
                        RetryTarget::Drive(1),
                        RetryTarget::Finding(0),
                    ]
                ),
                (shared_aged.clone(), 0, vec![RetryTarget::Drive(0)]),
                (drive_only, 0, vec![RetryTarget::Drive(1)]),
                (finding_only, 0, vec![RetryTarget::Finding(0)]),
                (
                    shared_aged,
                    expected_cutoff,
                    vec![RetryTarget::Finding(1), RetryTarget::Finding(2)]
                ),
            ]
        );
    }

    #[test]
    fn apply_retry_preserves_equal_byte_sibling_order_and_edge_cases() {
        let root = std::env::temp_dir().join("zzq-retry-order");
        let (mut app, _events) = bare_app(KnownDirs::default());
        let mut tree = node("root", 10 * GB);
        tree.unreadable = 6;
        let mut existing = node("Existing", 0);
        (existing.files, existing.denied, existing.unreadable) = (0, true, 1);
        tree.children = vec![existing];

        let alpha = root.join("Alpha");
        let beta = root.join("Beta");
        let gamma = root.join("Gamma");
        let small = root.join("Tiny");
        let case_match = root.join("existing"); // matches "Existing" case-insensitively
        let empty_rel = root.clone();

        app.drives.push(DriveState {
            info: test_drive(&root),
            tree,
            root_files: vec![],
            status: DriveStatus::Done(1.0),
            denied: vec![
                alpha.clone(),
                beta.clone(),
                gamma.clone(),
                small.clone(),
                case_match.clone(),
                empty_rel.clone(),
            ],
        });

        let jobs = app.retry_jobs();
        let results = vec![
            measured(2 * GB, 5, 0),     // Alpha: 2 GB
            measured(2 * GB, 5, 0),     // Beta: 2 GB (tie with Alpha)
            measured(5 * GB, 5, 0),     // Gamma: 5 GB (largest)
            measured(512 * 1024, 1, 0), // Tiny: < 1 MiB KEEP -> folded into other_bytes
            measured(2 * GB, 5, 0),     // existing -> updates "Existing" to 2 GB
            measured(9 * GB, 9, 0),     // root itself -> empty rel path, tree untouched
        ];
        app.apply_retry(&jobs, &results);

        let d = &app.drives[0];
        assert!(d.denied.is_empty());
        // Gamma (5 GB) first, then Existing (2 GB), Alpha (2 GB), Beta (2 GB) in stable order.
        let names: Vec<(&str, u64)> = d
            .tree
            .children
            .iter()
            .map(|c| (c.name.as_str(), c.bytes))
            .collect();
        assert_eq!(
            names,
            vec![
                ("Gamma", 5 * GB),
                ("Existing", 2 * GB),
                ("Alpha", 2 * GB),
                ("Beta", 2 * GB),
            ]
        );
        // Tiny (< 1 MiB) was folded into root.other_bytes, and empty_rel did not add 9 GB.
        assert_eq!(d.tree.other_bytes, 512 * 1024);
        assert_eq!(d.tree.bytes, 10 * GB + 11 * GB + 512 * 1024);
        assert!(!d.tree.child("Existing").unwrap().denied);
    }

    #[test]
    fn retry_large_batch_deduplicates_prunes_and_sorts_correctly() {
        const N: usize = 2_000;
        let root = std::env::temp_dir().join("zzq-retry-large");
        let (mut app, _events) = bare_app(KnownDirs::default());

        let mut tree = node("root", 0);
        tree.unreadable = N as u32;
        let mut denied = Vec::with_capacity(N);
        for i in 0..N {
            denied.push(root.join(format!("dir_{i:04}")));
        }
        app.drives.push(DriveState {
            info: test_drive(&root),
            tree,
            root_files: vec![],
            status: DriveStatus::Done(1.0),
            denied: denied.clone(),
        });

        let ff = crate::clean::tests::finding_for;
        let mut f = ff(vec![root.clone()], "windows-temp");
        f.unreadable = N as u32;
        f.denied = denied;
        app.checked.push(false);
        app.outcome.push(None);
        app.finding_drive.push(0);
        app.order[f.group as usize].push(0);
        app.findings.push(f);

        let jobs = app.retry_jobs();
        // Held finding has non-zero min_age_days, so each folder has a drive job and a finding job.
        assert_eq!(jobs.len(), N * 2);

        let mut results = Vec::with_capacity(jobs.len());
        for (idx, _) in jobs.iter().enumerate() {
            let folder_idx = idx % N;
            let bytes = ((folder_idx as u64) + 1) * 2 * 1024 * 1024;
            results.push(measured(bytes, 1, 0));
        }
        let note = app.apply_retry(&jobs, &results);
        assert!(
            note.contains("Measured 2,000 folders as administrator:"),
            "{note}"
        );
        assert!(app.drives[0].denied.is_empty());
        assert!(app.findings[0].denied.is_empty());
        assert_eq!(app.drives[0].tree.children.len(), N);
        assert!(
            app.drives[0]
                .tree
                .children
                .windows(2)
                .all(|w| w[0].bytes >= w[1].bytes),
            "drive tree children must be sorted descending by bytes"
        );
        assert_eq!(
            app.drives[0].tree.children[0].name,
            format!("dir_{:04}", N - 1)
        );
        assert_eq!(app.drives[0].tree.children[N - 1].name, "dir_0000");
    }

    /// Drains scanner events until nothing is being scanned.
    fn pump(app: &mut MopperApp) {
        let start = Instant::now();
        loop {
            app.drain_events();
            if app.scans_running == 0 && !app.restarting {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "scan never finished"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The window's whole path with a real scanner thread: scan, clean the
    /// thumbnail cache, then Scan again measures what is on disk now and
    /// forgets what cleaning did.
    #[test]
    fn history_is_kept_only_once_turned_on_and_says_what_grew() {
        let (base, mut dirs, ex) = setup("history");
        dirs.userprofile = Some(base.join("me"));
        let mopper = dirs.local_appdata.clone().unwrap().join("Mopper");
        const DAY0: u64 = 1_765_000_000;
        let scan_on = |clock: fn() -> u64, bytes: u64| {
            let mut f = crate::clean::tests::finding_for(vec![ex.clone()], "thumbnails");
            f.bytes = bytes;
            let mut app = app_with(dirs.clone(), base.clone(), f);
            (app.clock, app.cal) = (clock, history::utc_date);
            app.auto_done = true;
            app.scans_running = 0;
            app
        };

        // Off: a finished scan writes nothing, and the window offers it.
        let mut app = scan_on(|| DAY0, 10 * MB_);
        app.remember();
        assert!(!mopper.exists());
        let text = painted(|ui| app.draw(ui)).join("\n");
        assert!(
            text.contains("History · off") && text.contains("Turn on history"),
            "{text}"
        );

        // Turned on after the scan: this scan goes in, named by its rule only.
        app.apply(Clicks {
            history_on: true,
            ..Default::default()
        });
        app.flush_history();
        let file = std::fs::read_to_string(mopper.join(history::FILE)).unwrap();
        assert!(file.contains("\trule:thumbnails\n"), "{file}");
        assert!(
            !file.contains(&*base.to_string_lossy()) && !file.contains("Explorer"),
            "{file}"
        );
        assert!(app.history.changes.is_empty());

        // Three days later the cache is 500 MB bigger: the window says so at
        // the top of the list and in the row's evidence.
        let mut later = scan_on(|| DAY0 + 3 * 86_400, 510 * MB_);
        assert!(matches!(later.history.state, history::Loaded::On(_)));
        later.drain_events();
        later.remember();
        later.flush_history();
        let ch = &later.history.changes;
        assert_eq!(
            (ch.len(), ch[0].then, ch[0].grew()),
            (1, 10 * MB_, 500 * MB_)
        );
        later.history.open = true;
        later.open_row = Some(0);
        let text = painted(|ui| later.draw(ui)).join("\n");
        assert!(
            text.contains("What grew") && text.contains("+500 MB"),
            "{text}"
        );
        assert!(text.contains("it grew 500 MB since"), "{text}");

        // Forget history: the file and Mopper's folder are gone, and it's off.
        later.apply(Clicks {
            history_forget: true,
            ..Default::default()
        });
        later.flush_history();
        assert!(!mopper.exists());
        assert!(
            matches!(later.history.state, history::Loaded::Off) && later.history.changes.is_empty()
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A cleaning goes in the history too, so a later scan says how much
    /// came back since, measured from what was left.
    #[test]
    fn history_says_how_much_came_back_after_cleaning() {
        let (base, dirs, ex) = setup("history-clean");
        let mopper = dirs.local_appdata.clone().unwrap().join("Mopper");
        std::fs::write(ex.join("thumbcache_32.db"), vec![0u8; 3000]).unwrap();
        let mut app = app_with(dirs.clone(), base.clone(), scanned(vec![ex.clone()]));
        (app.clock, app.cal, app.auto_done) = (|| 1_765_000_000, history::utc_date, true);
        app.apply(Clicks {
            history_on: true,
            ..Default::default()
        });
        app.flush_history();
        clean_now(&mut app);
        app.flush_history();
        assert!(!ex.join("thumbcache_32.db").exists());
        let file = std::fs::read_to_string(mopper.join(history::FILE)).unwrap();
        assert!(file.contains("\t3000\t0\trule:thumbnails\n"), "{file}");

        // Two days later the cache is back, bigger than before.
        std::fs::write(ex.join("thumbcache_32.db"), vec![0u8; 5000]).unwrap();
        let mut later = app_with(dirs, base.clone(), scanned(vec![ex.clone()]));
        (later.clock, later.cal, later.auto_done) =
            (|| 1_765_000_000 + 2 * 86_400, history::utc_date, true);
        later.remember();
        later.flush_history();
        let ch = &later.history.changes[0];
        assert_eq!((ch.cleaned_from, ch.then, ch.now), (Some(3000), 0, 5000));
        // Under 100 MB: the row is behind "Show 1 more".
        later.show_more = [true, true];
        later.open_row = Some(0);
        let text = painted(|ui| later.draw(ui)).join("\n");
        assert!(text.contains("Mopper cleaned this on Dec 6, from 2.93 KB down to 0 B. This scan measured 4.88 KB."), "{text}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn retry_as_administrator_records_newly_complete_sizes_and_clears_gaps() {
        let (base, mut dirs, ex) = setup("history-retry");
        let root = PathBuf::from(r"C:\");
        dirs.programdata = Some(root.join("ProgramData"));
        dirs.windir = Some(root.join("Windows"));
        let mopper = dirs.local_appdata.clone().unwrap().join("Mopper");
        const DAY0: u64 = 1_765_000_000;
        const DAY3: u64 = DAY0 + 3 * 86_400;

        // Seed history from 3 days earlier with smaller sizes for thumbnails, ProgramData, and Windows.
        let mut h = history::History::new(DAY0);
        let thumb_f = crate::clean::tests::finding_for(
            vec![root.join("Users").join("me").join("Explorer")],
            "thumbnails",
        );
        let (thumb_key, thumb_basis) = history::key_of(&thumb_f).unwrap();
        let wt_f = crate::clean::tests::finding_for(
            vec![root.join("Windows").join("Temp")],
            "windows-temp",
        );
        let (wt_key, wt_basis) = history::key_of(&wt_f).unwrap();
        let c_basis = b'C' as u64;
        h.record(
            DAY0,
            history::utc_date,
            [
                history::Size {
                    at: 0,
                    key: thumb_key.clone(),
                    basis: thumb_basis,
                    bytes: 100 * MB_,
                },
                history::Size {
                    at: 0,
                    key: wt_key.clone(),
                    basis: wt_basis,
                    bytes: 100 * MB_,
                },
                history::Size {
                    at: 0,
                    key: "dir:programdata".into(),
                    basis: c_basis,
                    bytes: GB,
                },
                history::Size {
                    at: 0,
                    key: "dir:windows".into(),
                    basis: c_basis,
                    bytes: 10 * GB,
                },
            ],
        );
        history::save(&mopper, &h).unwrap();

        let (mut app, _tx) = bare_app(dirs);
        (
            app.clock,
            app.cal,
            app.auto_done,
            app.scans_running,
            app.can_elevate,
        ) = (|| DAY3, history::utc_date, true, 0, true);

        let mut tree = node("root", 20 * GB);
        let mut pd = node("ProgramData", 3 * GB);
        pd.unreadable = 1;
        let mut win = node("Windows", 15 * GB);
        win.unreadable = 1;
        tree.children = vec![win, pd];
        tree.unreadable = 2;
        let pd_locked = root.join("ProgramData").join("Locked");
        let wt_locked = root.join("Windows").join("Temp").join("Locked");
        app.drives.push(DriveState {
            info: test_drive(&root),
            tree,
            root_files: vec![],
            status: DriveStatus::Done(1.0),
            denied: vec![pd_locked.clone(), wt_locked.clone()],
        });

        let mut f_thumb = thumb_f;
        f_thumb.bytes = 500 * MB_; // +400 MB growth (already complete)
        let mut f_wt = wt_f;
        f_wt.bytes = 2 * GB;
        f_wt.unreadable = 1;
        f_wt.denied = vec![wt_locked.clone()];
        for f in [f_thumb, f_wt] {
            app.checked.push(f.default_selected());
            app.outcome.push(None);
            app.order[f.group as usize].push(app.findings.len());
            app.findings.push(f);
        }

        // Initial remember(): records thumbnails and used:C:, skips ProgramData, Windows, and windows-temp.
        app.remember();
        app.flush_history();
        assert_eq!(app.history.changes.len(), 1);
        assert_eq!(app.history.changes[0].key, thumb_key);
        assert_eq!(
            app.history.skipped,
            vec![history::Skipped {
                drive: 0,
                folders: vec!["ProgramData", "Windows folder"],
                findings: 1
            }]
        );
        app.history.open = true;
        let before_ui = painted(|ui| app.draw(ui)).join("\n");
        assert!(before_ui.contains("Not tracked yet because Windows refused some subfolders: ProgramData, Windows folder, plus 1 cache item."), "{before_ui}");
        assert!(before_ui.contains("Retry as administrator"), "{before_ui}");

        // Retry as administrator resolves ProgramData and Windows/Temp completely.
        fn fake_resolve(
            jobs: &[elevated::Job],
            _: &elevated::RetryCancel,
            on_one: &mut dyn FnMut(usize, elevated::Measured),
        ) -> Result<usize, elevated::Failure> {
            for (i, j) in jobs.iter().enumerate() {
                on_one(
                    i,
                    if j.path.to_string_lossy().contains("ProgramData") {
                        measured(2 * GB, 5, 0)
                    } else {
                        measured(GB, 3, 0)
                    },
                );
            }
            Ok(jobs.len())
        }
        app.retry_fn = fake_resolve;
        app.apply(Clicks {
            retry: true,
            ..Default::default()
        });
        finish(&mut app);
        app.flush_history();

        // Newly complete sizes are now saved to history.txt, changes are merged & sorted by growth, no duplicates.
        let file = std::fs::read_to_string(mopper.join(history::FILE)).unwrap();
        assert!(file.contains("\tdir:programdata\n"), "{file}");
        assert!(file.contains("\tdir:windows\n"), "{file}");
        assert!(file.contains("\trule:windows-temp\n"), "{file}");
        let keys: Vec<&str> = app.history.changes.iter().map(|c| c.key.as_str()).collect();
        // Windows: 10 GB -> 16 GB (+6 GB), ProgramData: 1 GB -> 5 GB (+4 GB), windows-temp: 100 MB -> 3 GB (+2.9 GB), thumbnails: 100 MB -> 500 MB (+400 MB)
        assert_eq!(
            keys,
            vec![
                "dir:windows",
                "dir:programdata",
                "rule:windows-temp",
                "rule:thumbnails"
            ]
        );
        assert!(
            app.history.skipped.is_empty(),
            "all gaps resolved: {:?}",
            app.history.skipped
        );

        // Calling remember() again does not duplicate comparisons.
        app.remember();
        app.flush_history();
        assert_eq!(app.history.changes.len(), 4);

        let after_ui = painted(|ui| app.draw(ui)).join("\n");
        assert!(
            !after_ui.contains("Not tracked yet because Windows refused some subfolders"),
            "{after_ui}"
        );
        let _ = std::fs::remove_dir_all(&base);
        let _ = ex;
    }

    #[test]
    fn remember_cleaned_notes_when_unreadable_finding_is_skipped() {
        let (base, dirs, ex) = setup("history-clean-skip");
        let mut f = crate::clean::tests::finding_for(vec![ex], "thumbnails");
        f.bytes = 5000;
        f.unreadable = 2;
        let mut app = app_with(dirs, base.clone(), f);
        (app.clock, app.cal, app.auto_done) = (|| 1_765_000_000, history::utc_date, true);
        app.apply(Clicks {
            history_on: true,
            ..Default::default()
        });
        app.flush_history();
        app.remember_cleaned(&[(0, 5000)]);
        app.flush_history();
        assert_eq!(
            app.history.note.as_deref(),
            Some("1 cleaned item wasn't saved to history because Windows refused some subfolders inside it.")
        );
        assert!(app.history.save_error.is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn retry_after_partial_forget_never_enables_history() {
        let (base, dirs, ex) = setup("history-delete-retry");
        let dir = dirs.local_appdata.clone().unwrap().join("Mopper");
        let f = crate::clean::tests::finding_for(vec![ex], "thumbnails");
        let mut app = app_with(dirs, base.clone(), f);
        app.turn_history_on();
        app.flush_history();
        assert!(dir.join(history::FILE).is_file());
        std::fs::create_dir(dir.join("history.tmp")).unwrap();
        app.forget_history();
        app.flush_history();
        assert!(app.history.forget_pending);
        std::fs::remove_dir(dir.join("history.tmp")).unwrap();
        app.retry_history();
        app.flush_history();
        assert!(!app.history.forget_pending);
        assert!(matches!(app.history.state, history::Loaded::Off));
        assert!(!dir.join(history::FILE).exists());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn unreadable_history_shows_top_warning_card_and_recovers_on_try_again() {
        let (base, dirs, ex) = setup("history-unreadable");
        let mopper = dirs.local_appdata.clone().unwrap().join("Mopper");
        std::fs::create_dir_all(&mopper).unwrap();
        std::fs::write(mopper.join(history::FILE), "mopper-history 99\n").unwrap();

        let mut f = crate::clean::tests::finding_for(vec![ex], "thumbnails");
        f.bytes = 400 * MB_;
        let mut app = app_with(dirs, base.clone(), f);
        (app.clock, app.cal, app.auto_done, app.scans_running) =
            (|| 1_765_000_000, history::utc_date, true, 0);
        assert!(matches!(app.history.state, history::Loaded::Unreadable(_)));

        // Top warning card appears immediately with Open folder, Try again, and Forget history.
        let text = painted(|ui| app.draw(ui)).join("\n");
        assert!(text.contains("History · can't be read"), "{text}");
        assert!(text.contains("The file was left as it is."), "{text}");
        assert!(
            text.contains("Open folder")
                && text.contains("Try again")
                && text.contains("Forget history"),
            "{text}"
        );

        // User fixes the file externally and clicks Try again.
        let mut valid = history::History::new(1_765_000_000 - 2 * 86_400);
        let (key, basis) = history::key_of(&app.findings[0]).unwrap();
        valid.record(
            1_765_000_000 - 2 * 86_400,
            history::utc_date,
            [history::Size {
                at: 0,
                key,
                basis,
                bytes: 100 * MB_,
            }],
        );
        history::save(&mopper, &valid).unwrap();

        app.apply(Clicks {
            history_retry: true,
            ..Default::default()
        });
        app.flush_history();
        assert!(matches!(app.history.state, history::Loaded::On(_)));
        assert_eq!(app.history.changes.len(), 1);
        assert_eq!(app.history.changes[0].grew(), 300 * MB_);
        let after = painted(|ui| app.draw(ui)).join("\n");
        assert!(!after.contains("History · can't be read"), "{after}");
        assert!(after.contains("What grew"), "{after}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn save_error_shows_top_warning_card_and_recovers_on_try_again() {
        let (base, dirs, ex) = setup("history-save-err");
        let mopper = dirs.local_appdata.clone().unwrap().join("Mopper");
        let mut f = crate::clean::tests::finding_for(vec![ex], "thumbnails");
        f.bytes = 250 * MB_;
        let mut app = app_with(dirs, base.clone(), f);
        (app.clock, app.cal, app.auto_done, app.scans_running) =
            (|| 1_765_000_000, history::utc_date, true, 0);
        app.apply(Clicks {
            history_on: true,
            ..Default::default()
        });
        app.flush_history();
        app.history.save_error =
            Some("Mopper couldn't save this scan to its history: access denied.".into());
        app.history.kept_keys.clear();

        let text = painted(|ui| app.draw(ui)).join("\n");
        assert!(text.contains("History · couldn't be saved"), "{text}");
        assert!(
            text.contains("Open folder")
                && text.contains("Try again")
                && text.contains("Forget history"),
            "{text}"
        );

        app.apply(Clicks {
            history_retry: true,
            ..Default::default()
        });
        app.flush_history();
        assert!(app.history.save_error.is_none());
        assert!(app.history.kept_keys.contains("rule:thumbnails"));
        assert!(mopper.join(history::FILE).exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn turn_history_on_and_retry_history_execute_single_save() {
        let (base, dirs, ex) = setup("history-single-save");
        let mopper = dirs.local_appdata.clone().unwrap().join("Mopper");
        let mut f = crate::clean::tests::finding_for(vec![ex], "thumbnails");
        f.bytes = 200 * MB_;
        let mut app = app_with(dirs, base.clone(), f);
        (app.clock, app.cal, app.auto_done, app.scans_running) =
            (|| 1_765_000_000, history::utc_date, true, 0);

        app.turn_history_on();
        app.flush_history();
        assert_eq!(
            app.history.worker.save_count(),
            1,
            "turn_history_on with a finished scan must perform exactly 1 save"
        );
        let file = std::fs::read_to_string(mopper.join(history::FILE)).unwrap();
        assert!(file.contains("\trule:thumbnails\n"), "{file}");

        // Simulate a failed scan save followed by retry_history in Loaded::On.
        app.history.kept_keys.clear();
        app.retry_history();
        app.flush_history();
        assert_eq!(
            app.history.worker.save_count(),
            2,
            "retry_history in Loaded::On must perform exactly 1 additional save"
        );
        assert!(app.history.kept_keys.contains("rule:thumbnails"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn failed_turn_history_on_restores_off_and_retries_cleanly() {
        let (base, dirs, ex) = setup("history-turn-on-fail");
        let mopper = dirs.local_appdata.clone().unwrap().join("Mopper");
        let mut f = crate::clean::tests::finding_for(vec![ex], "thumbnails");
        f.bytes = 150 * MB_;
        let mut app = app_with(dirs, base.clone(), f);
        (app.clock, app.cal, app.auto_done, app.scans_running) =
            (|| 1_765_000_000, history::utc_date, true, 0);
        // Put a plain file where the Mopper directory would be so save fails.
        std::fs::write(&mopper, b"blocker").unwrap();

        app.turn_history_on();
        app.flush_history();
        assert!(matches!(app.history.state, history::Loaded::Off));
        assert!(app.history.kept_keys.is_empty());
        assert!(app
            .history
            .save_error
            .as_deref()
            .is_some_and(|e| e.starts_with("Mopper couldn't turn history on:")));

        // Remove the blocker and click Try again.
        std::fs::remove_file(&mopper).unwrap();
        app.retry_history();
        app.flush_history();
        assert!(matches!(app.history.state, history::Loaded::On(_)));
        assert!(app.history.save_error.is_none());
        assert!(app.history.kept_keys.contains("rule:thumbnails"));
        assert!(mopper.join(history::FILE).is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stale_turn_on_save_that_created_the_file_switches_history_on() {
        let (base, dirs, ex) = setup("history-stale-turn-on");
        let f = crate::clean::tests::finding_for(vec![ex], "thumbnails");
        let mut app = app_with(dirs, base.clone(), f);
        let pending = |snapshot| PendingSave {
            snapshot,
            from_off: true,
            kind: SaveKind::TurnOn,
            keys: Vec::new(),
            changes: Vec::new(),
            cleaned: Vec::new(),
            note_on_ok: None,
        };
        app.history.state = history::Loaded::Off;
        app.history.op_gen = 2;
        app.history.pending = Some(PendingOp::Save(pending(history::History::default())));

        // A failed older save changes nothing.
        app.apply_stale_history_result(history::HistoryResult::Saved {
            op_gen: 1,
            result: Err("disk full".into()),
            saved: None,
        });
        assert!(matches!(app.history.state, history::Loaded::Off));
        assert!(matches!(&app.history.pending, Some(PendingOp::Save(p)) if p.from_off));

        // A successful older save means history.txt exists: history is on,
        // and a later failure of the merged save must not say it stays off.
        app.apply_stale_history_result(history::HistoryResult::Saved {
            op_gen: 1,
            result: Ok(()),
            saved: Some(history::History::default()),
        });
        assert!(matches!(app.history.state, history::Loaded::On(_)));
        assert!(matches!(
            &app.history.pending,
            Some(PendingOp::Save(p)) if !p.from_off && p.kind == SaveKind::Scan
        ));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn forget_while_save_queued_leaves_no_file_and_discards_superseded_save() {
        let (base, dirs, ex) = setup("history-save-then-forget");
        let mopper = dirs.local_appdata.clone().unwrap().join("Mopper");
        let mut f = crate::clean::tests::finding_for(vec![ex], "thumbnails");
        f.bytes = 180 * MB_;
        let mut app = app_with(dirs, base.clone(), f);
        (app.clock, app.cal, app.auto_done, app.scans_running) =
            (|| 1_765_000_000, history::utc_date, true, 0);

        app.history.worker.set_paused(true);
        app.turn_history_on();
        app.forget_history();
        app.history.worker.set_paused(false);
        app.flush_history();

        assert!(!mopper.exists());
        assert!(matches!(app.history.state, history::Loaded::Off));
        assert!(!app.history.forget_pending);
        assert!(app.history.kept_keys.is_empty());
        assert_eq!(
            app.history.note.as_deref(),
            Some("History forgotten: Mopper deleted its history file, and history is off.")
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn failed_forget_blocks_later_remember_until_retry_succeeds() {
        let (base, dirs, ex) = setup("history-forget-blocks-remember");
        let mopper = dirs.local_appdata.clone().unwrap().join("Mopper");
        let mut f = crate::clean::tests::finding_for(vec![ex], "thumbnails");
        f.bytes = 180 * MB_;
        let mut app = app_with(dirs, base.clone(), f);
        (app.clock, app.cal, app.auto_done, app.scans_running) =
            (|| 1_765_000_000, history::utc_date, true, 0);

        app.turn_history_on();
        app.flush_history();
        let saves_before = app.history.worker.save_count();

        std::fs::create_dir(mopper.join("history.tmp")).unwrap();
        app.forget_history();
        app.flush_history();
        assert!(app.history.forget_pending);
        assert!(app
            .history
            .save_error
            .as_deref()
            .is_some_and(|e| e.starts_with("Mopper couldn't delete its history file:")));

        // remember() must be blocked while forget_pending is true.
        app.remember();
        app.flush_history();
        assert_eq!(app.history.worker.save_count(), saves_before);

        std::fs::remove_dir(mopper.join("history.tmp")).unwrap();
        app.retry_history();
        app.flush_history();
        assert!(!app.history.forget_pending);
        assert!(matches!(app.history.state, history::Loaded::Off));
        assert!(!mopper.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn history_ui_dispatch_stays_nonblocking() {
        let (base, dirs, ex) = setup("history-dispatch-latency");
        let mut f = crate::clean::tests::finding_for(vec![ex], "thumbnails");
        f.bytes = 250 * MB_;
        let mut app = app_with(dirs, base.clone(), f);
        (app.clock, app.cal, app.auto_done, app.scans_running) =
            (|| 1_765_000_000, history::utc_date, true, 0);

        // Warm up thread spawn once before timing steady-state dispatch.
        app.turn_history_on();
        app.flush_history();
        app.forget_history();
        app.flush_history();

        let t0 = Instant::now();
        app.turn_history_on();
        let turn_on_us = t0.elapsed().as_micros();
        app.flush_history();

        app.history.kept_keys.clear();
        let t1 = Instant::now();
        app.remember();
        let remember_us = t1.elapsed().as_micros();
        app.flush_history();

        app.history.kept_keys.clear();
        let t2 = Instant::now();
        app.retry_history();
        let retry_us = t2.elapsed().as_micros();
        app.flush_history();

        let t3 = Instant::now();
        app.forget_history();
        let forget_us = t3.elapsed().as_micros();
        app.flush_history();

        eprintln!(
            "HISTORY DISPATCH LATENCY (us): turn_history_on={turn_on_us}, remember={remember_us}, retry_history={retry_us}, forget_history={forget_us}"
        );
        // Even in debug builds on a busy CI host, UI-thread dispatch should be well under 5 ms
        // (and < 1 ms in release mode).
        let max_us = if cfg!(debug_assertions) { 5_000 } else { 1_000 };
        assert!(turn_on_us < max_us, "turn_history_on took {turn_on_us} us");
        assert!(remember_us < max_us, "remember took {remember_us} us");
        assert!(retry_us < max_us, "retry_history took {retry_us} us");
        assert!(forget_us < max_us, "forget_history took {forget_us} us");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_again_after_cleaning_shows_what_is_on_disk_now() {
        let (base, dirs, ex) = setup("ui-rescan");
        let mb = 1024 * 1024;
        fs_write(&ex.join("thumbcache_32.db"), 2 * mb);
        settle();
        let drive = test_drive(&base);
        let (scan, h) = crate::scanner::tests::serving(vec![drive], dirs.clone());
        let mut app = MopperApp::with(scan, dirs);
        pump(&mut app);
        let header = painted(|ui| app.header(ui, &mut Clicks::default()));
        let i = app
            .findings
            .iter()
            .position(|f| f.rule == Some("thumbnails"))
            .expect("thumbnail row");
        assert_eq!(app.findings[i].bytes, 2 * mb as u64);
        assert!(header.iter().any(|t| t == "Scan again"), "{header:?}");
        app.checked = vec![false; app.findings.len()];
        app.checked[i] = true;
        app.start_cleaning();
        let start = Instant::now();
        while !matches!(&app.clean_state, CleanState::Running { handle, .. } if handle.as_ref().is_some_and(|h| h.is_finished()))
        {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "cleaner never finished"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        app.finish_cleaning();
        let dock = painted(|ui| app.dock(ui, &mut Clicks::default()));
        fs_write(&ex.join("thumbcache_48.db"), mb);
        app.apply(Clicks {
            scan_again: true,
            ..Default::default()
        });
        let cleared = (
            app.findings.len(),
            app.drives.len(),
            app.last_clean.is_none(),
            app.restarting,
        );
        pump(&mut app);
        let j = app
            .findings
            .iter()
            .position(|f| f.rule == Some("thumbnails"))
            .expect("thumbnail row after Scan again");
        eprintln!(
            "UI RESCAN: dock after cleaning {dock:?}; on click (rows, drives, result cleared, waiting for restart) {cleared:?}; after: {} B, outcome {:?}, ticked {}",
            app.findings[j].bytes,
            app.outcome[j].is_some(),
            app.checked[j]
        );
        assert!(dock.iter().any(|t| t == "Scan again"), "{dock:?}");
        assert_eq!(cleared, (0, 0, true, true));
        assert_eq!(app.findings[j].bytes, mb as u64);
        assert!(app.outcome.iter().all(Option::is_none) && app.last_clean.is_none());
        assert_eq!(app.checked[j], app.findings[j].default_selected());
        drop(app);
        h.join().unwrap();
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Scan again waits for scans and cleaning in progress, drops what the
    /// last scan sent after the click, and selects the same drive again.
    #[test]
    fn scan_again_drops_the_last_scans_events_and_keeps_the_drive() {
        let (events_tx, events) = std::sync::mpsc::channel();
        let (commands, commands_rx) = std::sync::mpsc::channel();
        let scan = Scan {
            events,
            commands,
            cancel: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Progress::default()),
        };
        let mut app = MopperApp::with(scan, KnownDirs::default());
        let (c, d) = (PathBuf::from(r"C:\"), PathBuf::from(r"D:\"));
        let row = |p: &std::path::Path, bytes| {
            let mut f = crate::clean::tests::finding_for(vec![p.join("Cache")], "thumbnails");
            f.bytes = bytes;
            f
        };
        let mut d_usb = test_drive(&d);
        d_usb.kind = DriveKind::Removable;
        events_tx
            .send(ScanEvent::Drives(vec![test_drive(&c), d_usb]))
            .unwrap();
        events_tx
            .send(ScanEvent::Finding(Box::new(row(&c, 100))))
            .unwrap();
        assert!(!app.can_scan_again(), "before the first scan ends");
        events_tx.send(ScanEvent::Done).unwrap();
        app.drain_events();
        assert!(app.can_scan_again());
        // The user scans the USB drive: Scan again waits for it.
        app.apply(Clicks {
            scan_drive: Some(1),
            drive: Some(1),
            ..Default::default()
        });
        let header = painted(|ui| app.header(ui, &mut Clicks::default()));
        assert!(
            !app.can_scan_again() && !header.iter().any(|t| t == "Scan again"),
            "{header:?}"
        );
        app.apply(Clicks {
            scan_again: true,
            ..Default::default()
        });
        assert!(!app.restarting, "a click while a scan runs does nothing");
        events_tx
            .send(ScanEvent::Finding(Box::new(row(&d, 200))))
            .unwrap();
        events_tx.send(ScanEvent::Done).unwrap();
        app.drain_events();
        app.clean_state = CleanState::Confirm;
        assert!(!app.can_scan_again(), "while a clean is being confirmed");
        app.clean_state = CleanState::Idle;
        app.apply(Clicks {
            scan_again: true,
            ..Default::default()
        });
        // Sent by the last scan after the click, before the scanner saw it.
        events_tx
            .send(ScanEvent::Finding(Box::new(row(&c, 999))))
            .unwrap();
        events_tx.send(ScanEvent::Done).unwrap();
        // The new scan: the USB drive is now the only one, and waits again.
        events_tx.send(ScanEvent::Restarted).unwrap();
        events_tx
            .send(ScanEvent::Drives(vec![{
                let mut u = test_drive(&d);
                u.kind = DriveKind::Removable;
                u
            }]))
            .unwrap();
        events_tx
            .send(ScanEvent::Finding(Box::new(row(&c, 300))))
            .unwrap();
        app.drain_events();
        let sent: Vec<String> = commands_rx
            .try_iter()
            .map(|c| match c {
                Command::ScanDrive(i) => format!("ScanDrive({i})"),
                Command::Rescan => "Rescan".into(),
                Command::Stop => "Stop".into(),
            })
            .collect();
        let sizes: Vec<u64> = app.findings.iter().map(|f| f.bytes).collect();
        eprintln!("RESCAN EVENTS: commands {sent:?}; rows after {sizes:?}; drive {} of {}; still scanning {}", app.drive_sel, app.drives.len(), app.scans_running);
        assert_eq!(sent, vec!["ScanDrive(1)".to_string(), "Rescan".into()]);
        assert_eq!(sizes, vec![300]);
        assert_eq!((app.drive_sel, app.drives[0].info.root.clone()), (0, d));
        assert!(matches!(app.drives[0].status, DriveStatus::NotScanned));
        assert_eq!(app.scans_running, 1);
        events_tx.send(ScanEvent::Done).unwrap();
        app.drain_events();
        assert!(app.can_scan_again());
    }

    fn run_timed_frame(
        ctx: &egui::Context,
        time: f64,
        draw: impl FnMut(&mut Ui),
    ) -> egui::FullOutput {
        let input = egui::RawInput {
            time: Some(time),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, draw);
        out.textures_delta.clear();
        out
    }

    fn collect_shapes(shapes: &[egui::epaint::ClippedShape]) -> Vec<&Shape> {
        fn walk<'a>(s: &'a Shape, out: &mut Vec<&'a Shape>) {
            match s {
                Shape::Vec(v) => v.iter().for_each(|x| walk(x, out)),
                other => out.push(other),
            }
        }
        let mut out = Vec::new();
        for cs in shapes {
            walk(&cs.shape, &mut out);
        }
        out
    }

    fn has_focus_ring(shapes: &[egui::epaint::ClippedShape]) -> bool {
        collect_shapes(shapes).into_iter().any(|s| matches!(s, Shape::Rect(r) if r.stroke.color == SHALLOWS && (r.stroke.width - 2.0).abs() < 0.01 && r.stroke_kind == egui::StrokeKind::Outside))
    }

    fn has_rect_fill(shapes: &[egui::epaint::ClippedShape], color: Color32) -> bool {
        collect_shapes(shapes)
            .into_iter()
            .any(|s| matches!(s, Shape::Rect(r) if r.fill == color))
    }

    fn has_rect_stroke(shapes: &[egui::epaint::ClippedShape], color: Color32) -> bool {
        collect_shapes(shapes)
            .into_iter()
            .any(|s| matches!(s, Shape::Rect(r) if r.stroke.color == color && r.stroke.width > 0.0))
    }

    fn has_line_color(shapes: &[egui::epaint::ClippedShape], color: Color32) -> bool {
        collect_shapes(shapes)
            .into_iter()
            .any(|s| matches!(s, Shape::LineSegment { stroke, .. } if stroke.color == color))
    }

    fn run_frame_events(
        ctx: &egui::Context,
        size: Vec2,
        events: Vec<egui::Event>,
        mut draw: impl FnMut(&mut Ui),
    ) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            update_keyboard_focus_mode(ui.ctx());
            draw(ui);
        });
        out.textures_delta.clear();
        out
    }

    fn wait_inspect(app: &mut MopperApp) {
        let start = Instant::now();
        while app.poll_inspect().is_some() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "inspect walk never finished"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Dropping a symbolic link reports that the folder is a link and reads
    /// zero files inside its target.
    #[test]
    fn inspect_refuses_symlinks_without_reading_target() {
        let base = std::env::temp_dir().join(format!("mopper-inspect-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let target = base.join("real-target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("secret.bin"), vec![0u8; 4096]).unwrap();
        let link_path = base.join("alias-link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link_path).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&target, &link_path).unwrap();

        let (mut app, tx) = bare_app(KnownDirs::default());
        tx.send(ScanEvent::Drives(vec![test_drive(&base)])).unwrap();
        app.drain_events();

        crate::walk::LISTED.lock().unwrap().clear();
        app.open_inspect(link_path.join("secret.bin"), false);
        assert!(matches!(
            app.inspected.as_ref().map(|i| &i.stage),
            Some(InspectStage::Link)
        ));
        app.open_inspect(link_path.clone(), false);
        assert!(matches!(
            app.inspected.as_ref().map(|i| &i.stage),
            Some(InspectStage::Link)
        ));
        let listed_in_target: Vec<PathBuf> = crate::walk::LISTED
            .lock()
            .unwrap()
            .iter()
            .filter(|p| is_within(p, &target))
            .cloned()
            .collect();
        assert!(
            listed_in_target.is_empty(),
            "must read zero files inside symlink target: {listed_in_target:?}"
        );

        let text = painted(|ui| app.inspected_block(ui, &mut Clicks::default())).join("\n");
        assert!(text.contains("symbolic link or junction"), "{text}");
        assert!(text.contains("zero files"), "{text}");
        assert!(app.poll_inspect().is_none(), "no idle repaints for link");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Dropping a folder on an unscanned USB or network drive does not read
    /// the drive until the user confirms the inline *Measure this folder* prompt.
    #[test]
    fn inspect_gates_unscanned_external_and_network_drives_until_confirmed() {
        let base =
            std::env::temp_dir().join(format!("mopper-inspect-consent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let usb_root = base.join("usb");
        let net_root = base.join("net");
        let usb_folder = usb_root.join("Photos");
        let net_folder = net_root.join("Shared");
        std::fs::create_dir_all(&usb_folder).unwrap();
        std::fs::create_dir_all(&net_folder).unwrap();
        std::fs::write(usb_folder.join("pic.jpg"), vec![0u8; 2048]).unwrap();
        std::fs::write(net_folder.join("doc.txt"), vec![0u8; 1024]).unwrap();

        let (mut app, tx) = bare_app(KnownDirs::default());
        let mut usb = test_drive(&usb_root);
        usb.kind = DriveKind::Removable;
        usb.label = "Backup USB".into();
        let mut net = test_drive(&net_root);
        net.kind = DriveKind::Network;
        net.label = "NAS".into();
        tx.send(ScanEvent::Drives(vec![usb, net])).unwrap();
        app.drain_events();

        // Unscanned removable drive: gated before reading anything.
        crate::walk::LISTED.lock().unwrap().clear();
        app.open_inspect(usb_folder.clone(), false);
        assert!(matches!(
            app.inspected.as_ref().map(|i| &i.stage),
            Some(InspectStage::NeedConsent {
                drive_kind: Some(DriveKind::Removable),
                ..
            })
        ));
        let listed_before: Vec<PathBuf> = crate::walk::LISTED
            .lock()
            .unwrap()
            .iter()
            .filter(|p| is_within(p, &usb_root))
            .cloned()
            .collect();
        assert!(
            listed_before.is_empty(),
            "must not read unscanned USB before consent: {listed_before:?}"
        );
        let prompt_text = painted(|ui| app.inspected_block(ui, &mut Clicks::default())).join("\n");
        assert!(prompt_text.contains("Measure this folder"), "{prompt_text}");

        // Confirming reads only that folder and completes.
        app.apply(Clicks {
            inspect_confirm: true,
            ..Default::default()
        });
        wait_inspect(&mut app);
        assert!(matches!(
            app.inspected.as_ref().map(|i| &i.stage),
            Some(InspectStage::Ready { .. })
        ));
        assert_eq!(
            app.inspected
                .as_ref()
                .and_then(|i| i.current_node())
                .map(|n| n.bytes),
            Some(2048)
        );
        assert!(
            app.poll_inspect().is_none(),
            "no idle repaints after completion"
        );

        // Unscanned network drive: also gated before reading anything.
        crate::walk::LISTED.lock().unwrap().clear();
        app.open_inspect(net_folder.clone(), false);
        assert!(matches!(
            app.inspected.as_ref().map(|i| &i.stage),
            Some(InspectStage::NeedConsent {
                drive_kind: Some(DriveKind::Network),
                ..
            })
        ));
        let listed_net: Vec<PathBuf> = crate::walk::LISTED
            .lock()
            .unwrap()
            .iter()
            .filter(|p| is_within(p, &net_root))
            .cloned()
            .collect();
        assert!(
            listed_net.is_empty(),
            "must not read unscanned network drive before consent: {listed_net:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Inspecting a deep folder (depth 5+) and folders smaller than 1 MiB shows
    /// exact explanation from `knowledge::explain`, lists small children with no
    /// depth cap, navigates via breadcrumbs, and closing frees state with zero
    /// idle repaints.
    #[test]
    fn inspect_measures_deep_and_small_folders_with_unlimited_breadcrumbs() {
        let base = std::env::temp_dir().join(format!("mopper-inspect-deep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let local = base
            .join("Users")
            .join("Alex")
            .join("AppData")
            .join("Local");
        let app_dir = local.join("Blender Foundation");
        let deep = app_dir
            .join("Blender")
            .join("4.2")
            .join("cache")
            .join("tiny");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("shader.bin"), vec![0u8; 512]).unwrap();
        std::fs::write(app_dir.join("config.txt"), vec![0u8; 256]).unwrap();

        let dirs = KnownDirs {
            userprofile: Some(base.join("Users").join("Alex")),
            local_appdata: Some(local.clone()),
            ..Default::default()
        };
        let (mut app, tx) = bare_app(dirs);
        tx.send(ScanEvent::Drives(vec![test_drive(&base)])).unwrap();
        tx.send(ScanEvent::InstalledApps(vec![InstalledApp {
            name: "Blender".into(),
            publisher: "Blender Foundation".into(),
            location: Some(base.join("Program Files").join("Blender Foundation")),
            ..Default::default()
        }]))
        .unwrap();
        app.drain_events();

        app.open_inspect(app_dir.clone(), false);
        wait_inspect(&mut app);

        let text = painted(|ui| app.inspected_block(ui, &mut Clicks::default())).join("\n");
        assert!(text.contains("Inspected folder"), "{text}");
        assert!(text.contains("Blender Foundation"), "{text}");
        assert!(text.contains("Blender data"), "{text}");
        assert!(text.contains("Why Mopper thinks this"), "{text}");
        assert!(text.contains("768 B"), "{text}");
        assert!(text.contains("Blender"), "{text}");
        assert!(text.contains("config.txt"), "{text}");
        assert!(text.contains("Show in Explorer"), "{text}");

        // Drill down 4 levels deeper inside the card (no depth cap, all < 1 MiB).
        for child in ["Blender", "4.2", "cache", "tiny"] {
            app.apply(Clicks {
                inspect_child: Some(child.into()),
                ..Default::default()
            });
        }
        assert_eq!(app.inspected.as_ref().unwrap().current_path(), deep);
        assert_eq!(
            app.inspected
                .as_ref()
                .and_then(|i| i.current_node())
                .map(|n| n.bytes),
            Some(512)
        );

        // Click ancestor breadcrumb back to `Blender`.
        app.apply(Clicks {
            inspect_breadcrumb: Some(app_dir.join("Blender")),
            ..Default::default()
        });
        assert_eq!(
            app.inspected.as_ref().unwrap().current_path(),
            app_dir.join("Blender")
        );
        assert_eq!(
            app.inspected
                .as_ref()
                .and_then(|i| i.current_node())
                .map(|n| n.bytes),
            Some(512)
        );

        // Close card: frees DirNode and returns to zero idle repaints.
        app.apply(Clicks {
            inspect_close: true,
            ..Default::default()
        });
        assert!(app.inspected.is_none());
        assert!(app.poll_inspect().is_none());

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Dropping a file explains it in place and offers to inspect its parent folder.
    #[test]
    fn inspect_file_explains_in_place_and_offers_parent() {
        let base = std::env::temp_dir().join(format!("mopper-inspect-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let file = base.join("pagefile.sys");
        std::fs::write(&file, vec![0u8; 1536]).unwrap();

        let (mut app, tx) = bare_app(KnownDirs::default());
        tx.send(ScanEvent::Drives(vec![test_drive(&base)])).unwrap();
        app.drain_events();

        app.open_inspect(file.clone(), false);
        assert!(matches!(
            app.inspected.as_ref().map(|i| &i.stage),
            Some(InspectStage::File { size: 1536 })
        ));
        let text = painted(|ui| app.inspected_block(ui, &mut Clicks::default())).join("\n");
        assert!(text.contains("pagefile.sys"), "{text}");
        assert!(text.contains("1.50 KB"), "{text}");
        assert!(text.contains("Inspect parent folder"), "{text}");

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let _ = step(&ctx, frame_input(), &mut app);
        // Tab to the safety pill while the inspector is open.
        let mut visible = false;
        for _ in 0..6 {
            let _ = step(
                &ctx,
                key_input(egui::Key::Tab, egui::Modifiers::NONE),
                &mut app,
            );
            let out = step(&ctx, frame_input(), &mut app);
            let shapes = flatten_shapes(&out);
            if shapes_contain_text(&shapes, "thumbnail and icon cache")
                || shapes_contain_text(&shapes, "Recycle Bin")
            {
                visible = true;
                break;
            }
        }
        assert!(visible, "safety tooltip should be visible");
        let _ = step(
            &ctx,
            key_input(egui::Key::Escape, egui::Modifiers::NONE),
            &mut app,
        );
        assert!(
            app.inspected.is_some(),
            "first Escape should dismiss only the tooltip"
        );
        let _ = step(&ctx, frame_input(), &mut app);
        let _ = step(
            &ctx,
            key_input(egui::Key::Escape, egui::Modifiers::NONE),
            &mut app,
        );
        assert!(app.inspected.is_none(), "Escape should close the inspector");
        assert_eq!(std::fs::metadata(&file).unwrap().len(), 1536);

        let _ = std::fs::remove_dir_all(&base);
    }

    /// *Choose folder…* opens the picker on a non-blocking thread and inspects
    /// the returned folder in place; *Choose folder…* and *Inspect* appear in
    /// both wide and narrow layouts.
    #[test]
    fn choose_folder_picker_and_inspect_links_work() {
        static PICK_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
        fn fake_pick() -> Option<PathBuf> {
            PICK_DIR.lock().unwrap().clone()
        }

        let base = std::env::temp_dir().join(format!("mopper-inspect-pick-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sub = base.join("Picked");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("a.bin"), vec![0u8; 2048]).unwrap();
        *PICK_DIR.lock().unwrap() = Some(sub.clone());

        let (mut app, tx) = bare_app(KnownDirs::default());
        app.pick_fn = fake_pick;
        tx.send(ScanEvent::Drives(vec![test_drive(&base)])).unwrap();
        tx.send(ScanEvent::DriveChild {
            drive: 0,
            node: DirNode {
                name: "Picked".into(),
                bytes: 2048,
                files: 1,
                other_bytes: 2048,
                ..Default::default()
            },
        })
        .unwrap();
        app.drain_events();
        app.open_folder = vec!["Picked".into()];
        app.details_open = true;

        let wide = painted(|ui| app.left_column(ui, &mut Clicks::default())).join("\n");
        let narrow = painted(|ui| app.narrow_strip(ui, &mut Clicks::default())).join("\n");
        assert!(
            wide.contains("Choose folder…") && wide.contains("Inspect"),
            "{wide}"
        );
        assert!(
            narrow.contains("Choose folder…") && narrow.contains("Inspect"),
            "{narrow}"
        );

        app.apply(Clicks {
            choose_folder: true,
            ..Default::default()
        });
        let start = Instant::now();
        while app.picker.is_some() {
            app.poll_inspect();
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "picker never finished"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        wait_inspect(&mut app);
        assert_eq!(app.inspected.as_ref().map(|i| i.current_path()), Some(sub));
        assert_eq!(
            app.inspected
                .as_ref()
                .and_then(|i| i.current_node())
                .map(|n| n.bytes),
            Some(2048)
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    fn click_at(
        ctx: &egui::Context,
        size: Vec2,
        pos: Pos2,
        draw: &mut impl FnMut(&mut Ui),
    ) -> egui::FullOutput {
        let mut press = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let mut out = ctx.run_ui(press.clone(), |ui| draw(ui));
        out.textures_delta.clear();
        press.events = vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let mut out = ctx.run_ui(press, |ui| draw(ui));
        out.textures_delta.clear();
        out
    }

    fn key_event(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn raw_input(events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0))),
            events,
            ..Default::default()
        }
    }

    fn run_keyboard_frame(
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        draw: impl FnMut(&mut Ui),
    ) -> egui::FullOutput {
        let mut draw = draw;
        let mut out = ctx.run_ui(raw_input(events), |ui| {
            update_keyboard_focus_mode(ui.ctx());
            draw(ui);
        });
        out.textures_delta.clear();
        out
    }

    fn count_meshes(shapes: &[egui::epaint::ClippedShape]) -> usize {
        fn walk(s: &Shape, n: &mut usize) {
            match s {
                Shape::Mesh(_) => *n += 1,
                Shape::Vec(v) => v.iter().for_each(|c| walk(c, n)),
                _ => {}
            }
        }
        let mut n = 0;
        for cs in shapes {
            walk(&cs.shape, &mut n);
        }
        n
    }

    #[test]
    fn tank_and_mini_tank_render_layered_meshes_and_fade_projection_out() {
        let (mut app, _tx) = bare_app(KnownDirs::default());
        app.scans_running = 0;
        app.scan.progress.drive.store(usize::MAX, Relaxed);
        app.reduced_motion = false;
        let drive = Drive {
            root: PathBuf::from(r"C:\"),
            label: "Windows".into(),
            kind: DriveKind::Internal,
            total: 150 << 30,
            free: 23 << 30,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };
        app.drives.push(DriveState {
            info: drive,
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(1.0),
            denied: vec![],
        });

        let ctx = egui::Context::default();
        setup_style(&ctx);
        // Warm up egui's initial frames.
        let _ = run_timed_frame(&ctx, 0.0, |_| {});
        let _ = run_timed_frame(&ctx, 0.016, |_| {});

        // Frame with positive selection -> emits water depth gradient mesh + reclaimable zone mesh (2 meshes).
        let out_sel = run_timed_frame(&ctx, 1.0, |ui| {
            let d = &app.drives[0];
            app.tank(ui, d, 10 << 30, Vec2::new(88.0, 320.0));
        });
        assert_eq!(
            count_meshes(&out_sel.shapes),
            2,
            "water gradient + reclaimable zone meshes"
        );

        // Clear selection at t=1.0 -> projection fades out smoothly instead of snapping off in one frame.
        let _ = run_timed_frame(&ctx, 1.0, |ui| {
            let d = &app.drives[0];
            app.tank(ui, d, 0, Vec2::new(88.0, 320.0));
        });
        let out_mid = run_timed_frame(&ctx, 1.0 + (motion::PROJECTION_FADE_S as f64) * 0.4, |ui| {
            let d = &app.drives[0];
            app.tank(ui, d, 0, Vec2::new(88.0, 320.0));
        });
        assert_eq!(
            count_meshes(&out_mid.shapes),
            2,
            "reclaimable zone still fading out mid-transition"
        );
        assert!(out_mid.viewport_output[&egui::ViewportId::ROOT]
            .repaint_delay
            .is_zero());

        // After fade duration -> only the water depth gradient mesh remains and repaints stop.
        let _ = run_timed_frame(&ctx, 1.0 + (motion::PROJECTION_FADE_S as f64) + 0.2, |ui| {
            let d = &app.drives[0];
            app.tank(ui, d, 0, Vec2::new(88.0, 320.0));
        });
        let out_idle =
            run_timed_frame(&ctx, 1.0 + (motion::PROJECTION_FADE_S as f64) + 0.3, |ui| {
                let d = &app.drives[0];
                app.tank(ui, d, 0, Vec2::new(88.0, 320.0));
            });
        assert_eq!(
            count_meshes(&out_idle.shapes),
            1,
            "only water depth gradient mesh after fade completes"
        );
        assert_eq!(
            out_idle.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            Duration::MAX
        );

        // Mini tank also uses a vertex-colored gradient mesh.
        let out_mini = run_timed_frame(&ctx, 2.0, |ui| {
            let (r, _) = ui.allocate_exact_size(Vec2::new(18.0, 26.0), Sense::hover());
            mini_tank(ui.painter(), r, &app.drives[0]);
        });
        assert_eq!(
            count_meshes(&out_mini.shapes),
            1,
            "mini_tank vertical gradient mesh"
        );
    }

    #[test]
    fn disclosures_animate_chevron_and_reveal_height_then_stop_repainting() {
        let f = crate::clean::tests::finding_for(vec![PathBuf::from(r"C:\Cache")], "thumbnails");
        let mut app = app_with(KnownDirs::default(), PathBuf::from(r"C:\"), f);
        app.scans_running = 0;
        app.reduced_motion = false;
        app.show_more = [true, true];

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let _ = run_timed_frame(&ctx, 0.0, |_| {});
        let _ = run_timed_frame(&ctx, 0.016, |_| {});

        // Closed state establishes baseline height.
        let mut h_closed = 0.0;
        let _ = run_timed_frame(&ctx, 1.0, |ui| {
            let start = ui.cursor().top();
            app.row(ui, 0, &mut Clicks::default(), false);
            h_closed = ui.cursor().top() - start;
        });

        // Open row -> animates height over ~180 ms.
        app.open_row = Some(0);
        let mut h_t0 = 0.0;
        let _ = run_timed_frame(&ctx, 1.016, |ui| {
            let start = ui.cursor().top();
            app.row(ui, 0, &mut Clicks::default(), false);
            h_t0 = ui.cursor().top() - start;
        });
        let mut h_mid = 0.0;
        let out_mid = run_timed_frame(&ctx, 1.016 + (motion::DISCLOSURE_S as f64) * 0.35, |ui| {
            let start = ui.cursor().top();
            app.row(ui, 0, &mut Clicks::default(), false);
            h_mid = ui.cursor().top() - start;
        });
        assert!(out_mid.viewport_output[&egui::ViewportId::ROOT]
            .repaint_delay
            .is_zero());

        // Settle past 180 ms -> full height reached and repaints stop.
        let mut h_open = 0.0;
        let _ = run_timed_frame(&ctx, 1.016 + (motion::DISCLOSURE_S as f64) + 0.1, |ui| {
            let start = ui.cursor().top();
            app.row(ui, 0, &mut Clicks::default(), false);
            h_open = ui.cursor().top() - start;
        });
        let out_idle = run_timed_frame(&ctx, 1.016 + (motion::DISCLOSURE_S as f64) + 0.2, |ui| {
            app.row(ui, 0, &mut Clicks::default(), false);
        });
        assert!(
            h_open > h_closed + 40.0,
            "opened row should grow taller: closed={h_closed}, open={h_open}"
        );
        assert!(h_mid > h_closed && h_mid < h_open, "mid-transition height should be intermediate: closed={h_closed}, t0={h_t0}, mid={h_mid}, open={h_open}");
        assert_eq!(
            out_idle.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            Duration::MAX
        );
    }

    #[test]
    fn active_states_render_progress_sweep_and_settle_to_zero_idle_repaints() {
        let (mut app, _tx) = bare_app(KnownDirs::default());
        app.scan.progress.drive.store(usize::MAX, Relaxed);
        app.reduced_motion = false;
        app.drives.push(DriveState {
            info: test_drive(Path::new(r"C:\")),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(0.5),
            denied: vec![],
        });

        // Active during scan.
        app.scans_running = 1;
        assert!(app.is_active());

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let _ = run_timed_frame(&ctx, 0.0, |_| {});
        let _ = run_timed_frame(&ctx, 0.016, |_| {});

        let out_active = run_timed_frame(&ctx, 1.0, |ui| {
            app.header(ui, &mut Clicks::default());
        });
        assert!(
            count_meshes(&out_active.shapes) >= 1,
            "active header should paint SHALLOWS sweep mesh"
        );

        // Uninstall waiting is also active.
        app.scans_running = 0;
        app.uninstall = Some(UninstallJob {
            app: InstalledApp {
                name: "TestApp".into(),
                ..Default::default()
            },
            stage: Stage::Waiting {
                checked: Instant::now(),
                gone: None,
                process: None,
                started: Instant::now(),
                exited: None,
            },
        });
        assert!(app.is_active());

        // Return to idle -> sweep fades out and draw() stops requesting repaints.
        app.uninstall = None;
        assert!(!app.is_active());
        let _ = run_timed_frame(&ctx, 1.1, |ui| app.draw(ui));
        let _ = run_timed_frame(&ctx, 1.6, |ui| app.draw(ui));
        let out_idle = run_timed_frame(&ctx, 2.0, |ui| app.draw(ui));
        assert_eq!(
            out_idle.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            Duration::MAX,
            "zero repaints at idle"
        );
    }

    #[test]
    fn reduced_motion_snaps_transitions_and_renders_static_hairline() {
        let f = crate::clean::tests::finding_for(vec![PathBuf::from(r"C:\Cache")], "thumbnails");
        let mut app = app_with(KnownDirs::default(), PathBuf::from(r"C:\"), f);
        app.scans_running = 0;
        app.reduced_motion = true;
        app.show_more = [true, true];

        let ctx = egui::Context::default();
        setup_style(&ctx);
        app.motion().apply_to_ctx(&ctx);
        let _ = run_timed_frame(&ctx, 0.0, |_| {});
        let _ = run_timed_frame(&ctx, 0.016, |_| {});

        // Opening a row completes in one frame with no repaint requested.
        let mut h_closed = 0.0;
        let _ = run_timed_frame(&ctx, 1.0, |ui| {
            let start = ui.cursor().top();
            app.row(ui, 0, &mut Clicks::default(), false);
            h_closed = ui.cursor().top() - start;
        });
        app.open_row = Some(0);
        let mut h_open_one_frame = 0.0;
        let out_open = run_timed_frame(&ctx, 1.016, |ui| {
            let start = ui.cursor().top();
            app.row(ui, 0, &mut Clicks::default(), false);
            h_open_one_frame = ui.cursor().top() - start;
        });
        assert!(
            h_open_one_frame > h_closed + 40.0,
            "reduced motion opens in one frame"
        );
        assert_eq!(
            out_open.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            Duration::MAX
        );

        // Active scan under reduced motion paints a static hairline (no moving sweep Mesh) and no 0ns repaint.
        app.scans_running = 1;
        let out_hdr = run_timed_frame(&ctx, 1.032, |ui| {
            app.header(ui, &mut Clicks::default());
        });
        assert_eq!(
            count_meshes(&out_hdr.shapes),
            0,
            "reduced motion uses static hairline, not moving sweep mesh"
        );
        assert_eq!(
            out_hdr.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            Duration::MAX
        );
    }

    fn run_viewport_frame(
        ctx: &egui::Context,
        time: f64,
        focused: bool,
        vp_info: egui::ViewportInfo,
        draw: impl FnMut(&mut Ui),
    ) -> egui::FullOutput {
        let mut input = egui::RawInput {
            time: Some(time),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            focused,
            ..Default::default()
        };
        input.viewports.insert(egui::ViewportId::ROOT, vp_info);
        let mut out = ctx.run_ui(input, draw);
        out.textures_delta.clear();
        out
    }

    #[test]
    fn focused_active_scan_paces_sweep_to_50ms_and_renders_mesh() {
        let (mut app, _tx) = bare_app(KnownDirs::default());
        app.scan.progress.drive.store(usize::MAX, Relaxed);
        app.reduced_motion = false;

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let _ = run_timed_frame(&ctx, 0.0, |_| {});
        let _ = run_timed_frame(&ctx, 0.016, |_| {});
        // Establish idle baseline so fade-in starts from 0.0.
        let _ = run_timed_frame(&ctx, 0.5, |ui| app.draw(ui));

        // Start active scan in focused viewport and advance past the 0.22 s fade-in.
        app.scans_running = 1;
        let _ = run_timed_frame(&ctx, 1.0, |ui| app.draw(ui));
        let _ = run_timed_frame(
            &ctx,
            1.0 + (motion::PROJECTION_FADE_S as f64) + 0.05,
            |ui| {
                app.draw(ui);
            },
        );
        let out = run_timed_frame(
            &ctx,
            1.0 + (motion::PROJECTION_FADE_S as f64) + 0.10,
            |ui| {
                app.draw(ui);
            },
        );
        let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        assert!(
            delay >= motion::SWEEP_FRAME_INTERVAL && !delay.is_zero(),
            "focused active scan must pace sweep to >= 50 ms (never 0), got {delay:?}"
        );
        assert_eq!(delay, motion::SWEEP_FRAME_INTERVAL);
        assert!(
            count_meshes(&out.shapes) >= 1,
            "focused active scan should render the moving sweep mesh"
        );

        // Simulate 10 s of focused active scan with a drive walk running:
        // scheduled frames must be capped at <= 200 (20 FPS).
        app.scan.progress.drive.store(0, Relaxed);
        let mut t = 2.0;
        let end = 12.0;
        let mut frames = 0usize;
        while t < end {
            let out_step = run_timed_frame(&ctx, t, |ui| app.draw(ui));
            let step_delay = out_step.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            assert!(
                step_delay >= motion::SWEEP_FRAME_INTERVAL,
                "step delay dropped below 50 ms: {step_delay:?}"
            );
            frames += 1;
            t += step_delay.as_secs_f64();
        }
        assert!(
            frames <= 200,
            "10 s focused active scan must schedule at most 200 frames, got {frames}"
        );
    }

    #[test]
    fn unfocused_minimized_and_occluded_active_scan_pauses_sweep_to_static_hairline() {
        let (mut app, _tx) = bare_app(KnownDirs::default());
        app.scan.progress.drive.store(usize::MAX, Relaxed);
        app.reduced_motion = false;
        app.scans_running = 1;

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let _ = run_timed_frame(&ctx, 0.0, |_| {});
        let _ = run_timed_frame(&ctx, 0.016, |_| {});
        // Warm up in focused state so sweep_alpha is settled at 1.0.
        let _ = run_timed_frame(&ctx, 1.0, |ui| app.draw(ui));

        // 1. RawInput.focused = false (no drive walk -> Duration::MAX, 0 sweep meshes).
        let out_unfocused =
            run_viewport_frame(&ctx, 1.1, false, egui::ViewportInfo::default(), |ui| {
                app.draw(ui);
            });
        assert_eq!(
            out_unfocused.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            Duration::MAX,
            "unfocused active scan with no drive walk must not schedule sweep repaints"
        );
        assert_eq!(
            count_meshes(&out_unfocused.shapes),
            0,
            "unfocused active scan must render static hairline with zero sweep meshes"
        );

        // 2. ViewportInfo.minimized = Some(true) with active drive walk -> >= 500 ms.
        app.scan.progress.drive.store(0, Relaxed);
        let minimized_vp = egui::ViewportInfo {
            minimized: Some(true),
            ..Default::default()
        };
        let out_min = run_viewport_frame(&ctx, 1.2, true, minimized_vp, |ui| app.draw(ui));
        assert!(
            out_min.viewport_output[&egui::ViewportId::ROOT].repaint_delay
                >= Duration::from_millis(500),
            "minimized active drive walk must honor 500 ms throttle, got {:?}",
            out_min.viewport_output[&egui::ViewportId::ROOT].repaint_delay
        );
        assert_eq!(
            count_meshes(&out_min.shapes),
            0,
            "minimized active scan must render static hairline with zero sweep meshes"
        );

        // 3. ViewportInfo.occluded = Some(true) with active drive walk -> >= 500 ms.
        let occluded_vp = egui::ViewportInfo {
            occluded: Some(true),
            ..Default::default()
        };
        let out_occ = run_viewport_frame(&ctx, 1.3, true, occluded_vp, |ui| app.draw(ui));
        assert!(
            out_occ.viewport_output[&egui::ViewportId::ROOT].repaint_delay
                >= Duration::from_millis(500),
            "occluded active drive walk must honor 500 ms throttle, got {:?}",
            out_occ.viewport_output[&egui::ViewportId::ROOT].repaint_delay
        );
        assert_eq!(
            count_meshes(&out_occ.shapes),
            0,
            "occluded active scan must render static hairline with zero sweep meshes"
        );

        // 4. Simulate 10 s of unfocused active drive walk: <= 20 frames (500 ms tick).
        let mut t = 2.0;
        let end = 12.0;
        let mut frames = 0usize;
        while t < end {
            let out_step =
                run_viewport_frame(&ctx, t, false, egui::ViewportInfo::default(), |ui| {
                    app.draw(ui);
                });
            let step_delay = out_step.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            assert!(
                step_delay >= Duration::from_millis(500),
                "unfocused drive walk delay dropped below 500 ms: {step_delay:?}"
            );
            frames += 1;
            t += step_delay.as_secs_f64();
        }
        assert!(
            frames <= 20,
            "10 s unfocused drive walk must schedule at most 20 frames, got {frames}"
        );

        // 5. Restoring focus immediately resumes the 50 ms moving sweep.
        let focused_vp = egui::ViewportInfo {
            focused: Some(true),
            minimized: Some(false),
            occluded: Some(false),
            ..Default::default()
        };
        let out_resumed = run_viewport_frame(&ctx, 12.1, true, focused_vp, |ui| app.draw(ui));
        assert_eq!(
            out_resumed.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            motion::SWEEP_FRAME_INTERVAL
        );
        assert!(
            count_meshes(&out_resumed.shapes) >= 1,
            "restoring focus must immediately resume the moving sweep mesh"
        );
    }

    #[test]
    fn uninstall_waiting_stage_pauses_sweep_and_polls_at_one_second() {
        let (mut app, _tx) = bare_app(KnownDirs::default());
        app.scan.progress.drive.store(usize::MAX, Relaxed);
        app.scans_running = 0;
        app.reduced_motion = false;
        app.uninstall = Some(UninstallJob {
            app: InstalledApp {
                name: "TestApp".into(),
                ..Default::default()
            },
            stage: Stage::Waiting {
                checked: Instant::now(),
                gone: None,
                process: None,
                started: Instant::now(),
                exited: None,
            },
        });
        assert!(app.is_active());

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let _ = run_timed_frame(&ctx, 0.0, |_| {});
        let _ = run_timed_frame(&ctx, 0.016, |_| {});

        // Focused viewport while uninstall is in Stage::Waiting must poll at 1 s
        // and paint the static hairline (zero sweep meshes).
        let out_wait = run_timed_frame(&ctx, 1.0, |ui| app.draw(ui));
        let delay = out_wait.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        assert_eq!(
            delay,
            Duration::from_secs(1),
            "Stage::Waiting must poll at 1 s even when focused, got {delay:?}"
        );
        assert_eq!(
            count_meshes(&out_wait.shapes),
            0,
            "Stage::Waiting must render static hairline with zero sweep meshes"
        );

        // If another active operation is also running, focused sweep animates at 50 ms.
        app.scans_running = 1;
        let out_both = run_timed_frame(&ctx, 1.1, |ui| app.draw(ui));
        assert_eq!(
            out_both.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            motion::SWEEP_FRAME_INTERVAL
        );
        assert!(
            count_meshes(&out_both.shapes) >= 1,
            "Stage::Waiting combined with an active scan should still animate the sweep"
        );
    }

    fn tab_events() -> Vec<egui::Event> {
        vec![egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]
    }

    fn enter_events() -> Vec<egui::Event> {
        vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]
    }

    #[test]
    fn control_primitives_show_hover_press_focus_and_respect_disabled() {
        let size = Vec2::new(600.0, 200.0);

        // 1. Filled enabled button: rest WATER, hover WATER_HOVER + PointingHand, press WATER_PRESSED, focus SHALLOWS ring.
        {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            let mut rect = Rect::NOTHING;
            let rest = run_frame_events(&ctx, size, vec![], |ui| {
                button(ui, "Clean now", true, true);
                rect = ui.min_rect();
            });
            assert!(has_rect_fill(&rest.shapes, WATER));
            assert!(!has_focus_ring(&rest.shapes));
            assert_eq!(rest.platform_output.cursor_icon, egui::CursorIcon::Default);

            let pos = rect.center();
            let hovered =
                run_frame_events(&ctx, size, vec![egui::Event::PointerMoved(pos)], |ui| {
                    button(ui, "Clean now", true, true);
                });
            assert!(has_rect_fill(&hovered.shapes, WATER_HOVER));
            assert_eq!(
                hovered.platform_output.cursor_icon,
                egui::CursorIcon::PointingHand
            );

            let pressed = run_frame_events(
                &ctx,
                size,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                |ui| {
                    button(ui, "Clean now", true, true);
                },
            );
            assert!(has_rect_fill(&pressed.shapes, WATER_PRESSED));

            // Focus via Tab, then activate via Enter.
            let _ = run_frame_events(&ctx, size, vec![egui::Event::PointerGone], |ui| {
                button(ui, "Clean now", true, true);
            });
            let focused = run_frame_events(&ctx, size, tab_events(), |ui| {
                button(ui, "Clean now", true, true);
            });
            assert!(has_focus_ring(&focused.shapes));
            let mut activated = false;
            let _ = run_frame_events(&ctx, size, enter_events(), |ui| {
                activated = button(ui, "Clean now", true, true);
            });
            assert!(activated, "Enter activates focused button");
        }

        // 2. Outlined enabled button & disabled button.
        {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            let mut rect = Rect::NOTHING;
            let _ = run_frame_events(&ctx, size, vec![], |ui| {
                button(ui, "Cancel", false, true);
                rect = ui.min_rect();
            });
            let pos = rect.center();
            let hovered =
                run_frame_events(&ctx, size, vec![egui::Event::PointerMoved(pos)], |ui| {
                    button(ui, "Cancel", false, true);
                });
            assert!(has_rect_fill(&hovered.shapes, CURRENT));
            assert_eq!(
                hovered.platform_output.cursor_icon,
                egui::CursorIcon::PointingHand
            );

            let pressed = run_frame_events(
                &ctx,
                size,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                |ui| {
                    button(ui, "Cancel", false, true);
                },
            );
            assert!(has_rect_fill(&pressed.shapes, ABYSS));

            // Disabled button: no hover fill, no PointingHand, no focus ring.
            let dctx = egui::Context::default();
            setup_style(&dctx);
            let mut drect = Rect::NOTHING;
            let _ = run_frame_events(&dctx, size, vec![], |ui| {
                button(ui, "Nothing selected", true, false);
                drect = ui.min_rect();
            });
            let dpos = drect.center();
            let dhovered =
                run_frame_events(&dctx, size, vec![egui::Event::PointerMoved(dpos)], |ui| {
                    button(ui, "Nothing selected", true, false);
                });
            assert_eq!(
                dhovered.platform_output.cursor_icon,
                egui::CursorIcon::Default
            );
            assert!(!has_rect_fill(&dhovered.shapes, WATER_HOVER));
            assert!(!has_rect_fill(&dhovered.shapes, CURRENT));
            assert!(has_rect_stroke(&dhovered.shapes, SHORE));
            let dfocused = run_frame_events(&dctx, size, tab_events(), |ui| {
                button(ui, "Nothing selected", true, false);
            });
            assert!(!has_focus_ring(&dfocused.shapes));
        }

        // 3. Text link: underline on hover, dimmed underline on press, focus ring on Tab.
        {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            let mut rect = Rect::NOTHING;
            let rest = run_frame_events(&ctx, size, vec![], |ui| {
                link(ui, "Drive details", 13.0);
                rect = ui.min_rect();
            });
            assert!(!has_line_color(&rest.shapes, SHALLOWS));

            let pos = rect.center();
            let hovered =
                run_frame_events(&ctx, size, vec![egui::Event::PointerMoved(pos)], |ui| {
                    link(ui, "Drive details", 13.0);
                });
            assert!(has_line_color(&hovered.shapes, SHALLOWS));
            assert_eq!(
                hovered.platform_output.cursor_icon,
                egui::CursorIcon::PointingHand
            );

            let pressed = run_frame_events(
                &ctx,
                size,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                |ui| {
                    link(ui, "Drive details", 13.0);
                },
            );
            assert!(has_line_color(
                &pressed.shapes,
                SHALLOWS.gamma_multiply(0.75)
            ));

            let focused = run_frame_events(&ctx, size, tab_events(), |ui| {
                link(ui, "Drive details", 13.0);
            });
            assert!(has_focus_ring(&focused.shapes));
        }

        // 4. Chip: CURRENT hover, ABYSS press, focus ring, PointingHand.
        {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            let mut rect = Rect::NOTHING;
            let _ = run_frame_events(&ctx, size, vec![], |ui| {
                chip(ui, "C: 22 GB free", true);
                rect = ui.min_rect();
            });
            let pos = rect.center();
            let hovered =
                run_frame_events(&ctx, size, vec![egui::Event::PointerMoved(pos)], |ui| {
                    chip(ui, "C: 22 GB free", true);
                });
            assert!(has_rect_fill(&hovered.shapes, CURRENT));
            assert_eq!(
                hovered.platform_output.cursor_icon,
                egui::CursorIcon::PointingHand
            );

            let pressed = run_frame_events(
                &ctx,
                size,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                |ui| {
                    chip(ui, "C: 22 GB free", true);
                },
            );
            assert!(has_rect_fill(&pressed.shapes, ABYSS));

            let focused = run_frame_events(&ctx, size, tab_events(), |ui| {
                chip(ui, "C: 22 GB free", true);
            });
            assert!(has_focus_ring(&focused.shapes));
        }

        // 5. Folder row: interactive when can_open, static when !can_open.
        {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            let mut rect = Rect::NOTHING;
            let _ = run_frame_events(&ctx, size, vec![], |ui| {
                folder_row(
                    ui,
                    FolderRow {
                        name: "Users",
                        bytes: 1024,
                        partial: false,
                        can_open: true,
                        open: false,
                        openness: 0.0,
                        depth: 0,
                    },
                );
                rect = ui.min_rect();
            });
            let pos = rect.center();
            let hovered =
                run_frame_events(&ctx, size, vec![egui::Event::PointerMoved(pos)], |ui| {
                    folder_row(
                        ui,
                        FolderRow {
                            name: "Users",
                            bytes: 1024,
                            partial: false,
                            can_open: true,
                            open: false,
                            openness: 0.0,
                            depth: 0,
                        },
                    );
                });
            assert!(has_rect_fill(&hovered.shapes, CURRENT));
            assert_eq!(
                hovered.platform_output.cursor_icon,
                egui::CursorIcon::PointingHand
            );

            let pressed = run_frame_events(
                &ctx,
                size,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                |ui| {
                    folder_row(
                        ui,
                        FolderRow {
                            name: "Users",
                            bytes: 1024,
                            partial: false,
                            can_open: true,
                            open: false,
                            openness: 0.0,
                            depth: 0,
                        },
                    );
                },
            );
            assert!(has_rect_fill(&pressed.shapes, DEEP));

            let focused = run_frame_events(&ctx, size, tab_events(), |ui| {
                folder_row(
                    ui,
                    FolderRow {
                        name: "Users",
                        bytes: 1024,
                        partial: false,
                        can_open: true,
                        open: false,
                        openness: 0.0,
                        depth: 0,
                    },
                );
            });
            assert!(has_focus_ring(&focused.shapes));

            // Non-openable folder row has no hover/cursor/focus.
            let nctx = egui::Context::default();
            setup_style(&nctx);
            let mut nrect = Rect::NOTHING;
            let _ = run_frame_events(&nctx, size, vec![], |ui| {
                folder_row(
                    ui,
                    FolderRow {
                        name: "Files",
                        bytes: 512,
                        partial: false,
                        can_open: false,
                        open: false,
                        openness: 0.0,
                        depth: 1,
                    },
                );
                nrect = ui.min_rect();
            });
            let nhovered = run_frame_events(
                &nctx,
                size,
                vec![egui::Event::PointerMoved(nrect.center())],
                |ui| {
                    folder_row(
                        ui,
                        FolderRow {
                            name: "Files",
                            bytes: 512,
                            partial: false,
                            can_open: false,
                            open: false,
                            openness: 0.0,
                            depth: 1,
                        },
                    );
                },
            );
            assert_eq!(
                nhovered.platform_output.cursor_icon,
                egui::CursorIcon::Default
            );
            assert!(!has_rect_fill(&nhovered.shapes, CURRENT));
        }
        // 6. Collapsible card header (closed and open) & checkbox states.
        {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            let mut rect = Rect::NOTHING;
            let _ = run_frame_events(&ctx, size, vec![], |ui| {
                let (r, resp) = ui.allocate_exact_size(Vec2::new(300.0, 50.0), Sense::click());
                let state = ControlState::of(ui, &resp, true);
                paint_card_header(ui, r, false, &resp, state);
                rect = r;
            });
            let pos = rect.center();
            let hovered_closed =
                run_frame_events(&ctx, size, vec![egui::Event::PointerMoved(pos)], |ui| {
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(300.0, 50.0), Sense::click());
                    let state = ControlState::of(ui, &resp, true);
                    paint_card_header(ui, r, false, &resp, state);
                });
            assert!(has_rect_fill(&hovered_closed.shapes, CURRENT));
            assert!(has_rect_stroke(&hovered_closed.shapes, OUTLINE));
            assert_eq!(
                hovered_closed.platform_output.cursor_icon,
                egui::CursorIcon::PointingHand
            );

            let hovered_open =
                run_frame_events(&ctx, size, vec![egui::Event::PointerMoved(pos)], |ui| {
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(300.0, 50.0), Sense::click());
                    let state = ControlState::of(ui, &resp, true);
                    paint_card_header(ui, r, true, &resp, state);
                });
            assert!(has_rect_stroke(&hovered_open.shapes, OUTLINE));

            let pressed = run_frame_events(
                &ctx,
                size,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                |ui| {
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(300.0, 50.0), Sense::click());
                    let state = ControlState::of(ui, &resp, true);
                    paint_card_header(ui, r, false, &resp, state);
                },
            );
            assert!(has_rect_fill(&pressed.shapes, ABYSS));

            let focused = run_frame_events(&ctx, size, tab_events(), |ui| {
                let (r, resp) = ui.allocate_exact_size(Vec2::new(300.0, 50.0), Sense::click());
                let state = ControlState::of(ui, &resp, true);
                paint_card_header(ui, r, false, &resp, state);
            });
            assert!(has_focus_ring(&focused.shapes));
        }

        // 7. Checkbox: hover highlights border in SHALLOWS, press shifts fill, focus paints ring.
        {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            let mut rect = Rect::NOTHING;
            let _ = run_frame_events(&ctx, size, vec![], |ui| {
                let (r, resp) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
                let state = ControlState::of(ui, &resp, true);
                checkbox(ui, r, 2, true, &resp, state);
                rect = r;
            });
            let pos = rect.center();
            let hovered =
                run_frame_events(&ctx, size, vec![egui::Event::PointerMoved(pos)], |ui| {
                    let (r, resp) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
                    let state = ControlState::of(ui, &resp, true);
                    checkbox(ui, r, 2, true, &resp, state);
                });
            assert!(has_rect_stroke(&hovered.shapes, SHALLOWS));
            assert_eq!(
                hovered.platform_output.cursor_icon,
                egui::CursorIcon::PointingHand
            );

            let pressed = run_frame_events(
                &ctx,
                size,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                |ui| {
                    let (r, resp) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
                    let state = ControlState::of(ui, &resp, true);
                    checkbox(ui, r, 2, true, &resp, state);
                },
            );
            assert!(has_rect_fill(&pressed.shapes, MIST));

            let focused = run_frame_events(&ctx, size, tab_events(), |ui| {
                let (r, resp) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
                let state = ControlState::of(ui, &resp, true);
                checkbox(ui, r, 0, true, &resp, state);
            });
            assert!(has_focus_ring(&focused.shapes));
        }
    }

    #[test]
    fn full_screen_tab_traversal_shows_focus_ring_in_wide_and_narrow_layouts() {
        let mut f =
            crate::clean::tests::finding_for(vec![PathBuf::from(r"C:\Cache")], "thumbnails");
        f.bytes = 250 * 1024 * 1024;
        let mut app = app_with(KnownDirs::default(), PathBuf::from(r"C:\"), f);
        app.drives.push(DriveState {
            info: test_drive(std::path::Path::new(r"D:\")),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::NotScanned,
            denied: vec![],
        });
        app.drives[0].info.recycle_bin = 500 * 1024 * 1024;
        app.auto_done = true;
        app.scans_running = 0; // The fixture starts with one pending scan. Exercise genuine idle state.
        app.apps_loaded = true;
        app.scan.progress.drive.store(usize::MAX, Relaxed);

        for size in [Vec2::new(1280.0, 900.0), Vec2::new(900.0, 900.0)] {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            // Warm up egui's initial sizing pass, then verify idle frame schedules no continuous repaint.
            for _ in 0..3 {
                let _ = run_frame_events(&ctx, size, vec![], |ui| app.draw(ui));
            }
            let idle = run_frame_events(&ctx, size, vec![], |ui| app.draw(ui));
            assert!(!has_focus_ring(&idle.shapes));
            let delay = idle
                .viewport_output
                .values()
                .next()
                .map(|v| v.repaint_delay)
                .unwrap_or(Duration::MAX);
            assert_eq!(
                delay,
                Duration::MAX,
                "idle frame must not schedule continuous repaints"
            );

            // Tabbing across the screen highlights multiple distinct controls with the SHALLOWS focus ring.
            let mut focused_ids = std::collections::HashSet::new();
            for step in 0..12 {
                let out = run_frame_events(&ctx, size, tab_events(), |ui| app.draw(ui));
                if let Some(id) = ctx.memory(|m| m.focused()) {
                    assert!(has_focus_ring(&out.shapes), "Tab step {step} (focused={id:?}) must paint a SHALLOWS focus ring at {size:?}");
                    focused_ids.insert(id);
                }
            }
            assert!(
                focused_ids.len() >= 5,
                "expected Tab to visit >=5 controls at {size:?}, got {}",
                focused_ids.len()
            );
        }
    }

    #[test]
    fn copying_finding_path_and_hibernation_command_emits_copy_text() {
        let path1 =
            PathBuf::from(r"C:\Users\Alex\AppData\Local\Google\Chrome\User Data\Default\Cache");
        let path2 = PathBuf::from(
            r"C:\Users\Alex\AppData\Local\Google\Chrome\User Data\Default\Code Cache",
        );
        let mut f =
            crate::clean::tests::finding_for(vec![path1.clone(), path2.clone()], "thumbnails");
        f.bytes = 256 << 20;
        let mut app = app_with(KnownDirs::default(), PathBuf::from(r"C:\"), f);
        app.scans_running = 0;
        app.auto_done = true;
        app.drives[0]
            .root_files
            .push(("hiberfil.sys".into(), 12 << 30));
        app.open_row = Some(0);
        app.managed_open = true;
        app.directions = Some(
            "Open Terminal as administrator and run: powercfg /h off. Run powercfg /h on to undo.",
        );

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let size = Vec2::new(1280.0, 1200.0);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        };

        // Initial layout frame to locate the Copy and Copy command links.
        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();
        let texts = placed(&out);
        let copy_links: Vec<&Placed> = texts.iter().filter(|p| p.text == "Copy").collect();
        assert_eq!(
            copy_links.len(),
            2,
            "expected two Copy links for the two paths"
        );
        let cmd_link = texts
            .iter()
            .find(|p| p.text == "Copy command")
            .expect("expected Copy command link");
        let first_copy_center = copy_links[0].rect.center();
        let cmd_center = cmd_link.rect.center();

        // Click the first path's Copy link and verify OutputCommand::CopyText.
        let out = click_at(&ctx, size, first_copy_center, &mut |ui| app.draw(ui));
        assert!(
            out.platform_output.commands.iter().any(|cmd| matches!(cmd, egui::OutputCommand::CopyText(t) if t == &path1.display().to_string())),
            "expected CopyText for first path, got {:?}",
            out.platform_output.commands
        );
        let mut after_path = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        after_path.textures_delta.clear();
        let after_texts: Vec<String> = placed(&after_path).into_iter().map(|p| p.text).collect();
        assert!(after_texts.iter().any(|t| t == "Copied"), "{after_texts:?}");
        assert!(
            after_texts.iter().any(|t| t == "Copy"),
            "second path should still show Copy: {after_texts:?}"
        );

        // Click Copy command and verify OutputCommand::CopyText("powercfg /h off").
        let out = click_at(&ctx, size, cmd_center, &mut |ui| app.draw(ui));
        assert!(
            out.platform_output.commands.iter().any(
                |cmd| matches!(cmd, egui::OutputCommand::CopyText(t) if t == "powercfg /h off")
            ),
            "expected CopyText for powercfg /h off, got {:?}",
            out.platform_output.commands
        );
        let mut after_cmd = ctx.run_ui(input, |ui| app.draw(ui));
        after_cmd.textures_delta.clear();
        let after_cmd_texts: Vec<String> = placed(&after_cmd).into_iter().map(|p| p.text).collect();
        assert!(
            after_cmd_texts.iter().any(|t| t == "Copied"),
            "{after_cmd_texts:?}"
        );
        assert!(
            !after_cmd_texts.iter().any(|t| t == "Copy command"),
            "{after_cmd_texts:?}"
        );
    }

    fn focus_strokes(shapes: &[egui::epaint::ClippedShape]) -> Vec<(Rect, Stroke)> {
        fn walk(s: &egui::Shape, out: &mut Vec<(Rect, Stroke)>) {
            match s {
                egui::Shape::Rect(r)
                    if (r.stroke.width - 2.0).abs() < f32::EPSILON
                        && (r.stroke.color == SHALLOWS || r.stroke.color == FOAM) =>
                {
                    out.push((r.rect, r.stroke));
                }
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        shapes.iter().for_each(|c| walk(&c.shape, &mut out));
        out
    }

    fn keyboard_test_app() -> (MopperApp, std::sync::mpsc::Receiver<Command>) {
        let (events_tx, events) = std::sync::mpsc::channel();
        drop(events_tx);
        let (commands, commands_rx) = std::sync::mpsc::channel();
        let progress = Arc::new(Progress::default());
        progress.drive.store(usize::MAX, Relaxed);
        let scan = Scan {
            events,
            commands,
            cancel: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(AtomicBool::new(false)),
            progress,
        };
        let mut app = MopperApp::with(scan, KnownDirs::default());
        let root = PathBuf::from(r"C:\");
        app.drives.push(DriveState {
            info: test_drive(&root),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(0.5),
            denied: vec![],
        });
        let mut f = crate::clean::tests::finding_for(vec![root.join("Cache")], "thumbnails");
        f.bytes = 200 * 1024 * 1024;
        app.order[f.group as usize].push(0);
        app.checked.push(true);
        app.outcome.push(None);
        app.findings.push(f);
        app.scans_running = 0;
        app.auto_done = true;
        (app, commands_rx)
    }

    #[test]
    fn keyboard_focus_rings_paint_with_water_palette_and_skip_disabled() {
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let draw_controls = |ui: &mut Ui| {
            button(ui, "Primary", true, true);
            button(ui, "Disabled", true, false);
            button(ui, "Secondary", false, true);
            folder_row(
                ui,
                FolderRow {
                    name: "Locked folder",
                    bytes: 1024,
                    partial: false,
                    can_open: false,
                    open: false,
                    openness: 0.0,
                    depth: 0,
                },
            );
            link(ui, "Action link", 13.0);
            chip(ui, "C: 10 GB", true);
        };

        // No focus initially: no focus ring strokes.
        let out0 = run_keyboard_frame(&ctx, vec![], draw_controls);
        assert!(
            focus_strokes(&out0.shapes).is_empty(),
            "unfocused frame must paint no focus rings"
        );

        // Tab 1: Primary (WATER-filled) gets 44 px button height.
        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Tab)], draw_controls);
        let out1 = run_keyboard_frame(&ctx, vec![], draw_controls);
        let s1 = focus_strokes(&out1.shapes);
        assert_eq!(s1.len(), 1, "expected 1 focus ring on Primary: {s1:?}");
        assert_eq!(s1[0].1, Stroke::new(2.0, SHALLOWS));

        // Tab 2: skips Disabled button, lands on Secondary (dark surface -> SHALLOWS).
        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Tab)], draw_controls);
        let out2 = run_keyboard_frame(&ctx, vec![], draw_controls);
        let s2 = focus_strokes(&out2.shapes);
        assert_eq!(s2.len(), 1, "expected 1 focus ring on Secondary: {s2:?}");
        assert_eq!(s2[0].1, Stroke::new(2.0, SHALLOWS));

        // Tab 3: skips non-openable folder_row, lands on Action link (SHALLOWS).
        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Tab)], draw_controls);
        let out3 = run_keyboard_frame(&ctx, vec![], draw_controls);
        let s3 = focus_strokes(&out3.shapes);
        assert_eq!(s3.len(), 1, "expected 1 focus ring on Action link: {s3:?}");
        assert_eq!(s3[0].1, Stroke::new(2.0, SHALLOWS));

        // Tab 4: lands on chip (SHALLOWS).
        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Tab)], draw_controls);
        let out4 = run_keyboard_frame(&ctx, vec![], draw_controls);
        let s4 = focus_strokes(&out4.shapes);
        assert_eq!(s4.len(), 1, "expected 1 focus ring on chip: {s4:?}");
        assert_eq!(s4[0].1, Stroke::new(2.0, SHALLOWS));
    }

    #[test]
    fn keyboard_space_and_enter_on_focused_row() {
        let (mut app, _rx) = keyboard_test_app();
        let ctx = egui::Context::default();
        setup_style(&ctx);

        // Initial frame so widgets register with egui's focus memory.
        let _ = run_keyboard_frame(&ctx, vec![], |ui| app.draw(ui));

        // Tab until the wide finding row has focus (SHALLOWS ring wider than 400 px).
        let mut found_row = false;
        for _ in 0..16 {
            let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Tab)], |ui| app.draw(ui));
            let out = run_keyboard_frame(&ctx, vec![], |ui| app.draw(ui));
            if focus_strokes(&out.shapes)
                .iter()
                .any(|(r, s)| s.color == SHALLOWS && r.width() > 400.0)
            {
                found_row = true;
                break;
            }
        }
        assert!(
            found_row,
            "Tab must reach the finding row with a SHALLOWS focus ring"
        );
        assert!(app.checked[0] && app.open_row.is_none());

        // Space toggles selection without opening the row.
        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Space)], |ui| app.draw(ui));
        assert!(
            !app.checked[0],
            "Space on a focused selectable row must untick it"
        );
        assert!(
            app.open_row.is_none(),
            "Space on a focused selectable row must not open it"
        );

        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Space)], |ui| app.draw(ui));
        assert!(app.checked[0], "Space again must tick it back");
        assert!(app.open_row.is_none());

        // Enter toggles row expansion without changing selection.
        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Enter)], |ui| app.draw(ui));
        assert_eq!(app.open_row, Some(0), "Enter on a focused row must open it");
        assert!(app.checked[0], "Enter must not change selection");

        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Enter)], |ui| app.draw(ui));
        assert_eq!(app.open_row, None, "Enter again must collapse the row");
        assert!(app.checked[0]);
    }

    #[test]
    fn keyboard_f5_rescans_only_when_allowed() {
        let (mut app, commands_rx) = keyboard_test_app();
        let ctx = egui::Context::default();
        setup_style(&ctx);

        // Blocked during an active scan.
        app.scans_running = 1;
        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::F5)], |ui| app.draw(ui));
        assert!(!app.restarting && commands_rx.try_recv().is_err());

        // Blocked during cleanup confirmation.
        app.scans_running = 0;
        app.clean_state = CleanState::Confirm;
        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::F5)], |ui| app.draw(ui));
        assert!(!app.restarting && commands_rx.try_recv().is_err());

        // Blocked during an active uninstall.
        app.clean_state = CleanState::Idle;
        app.uninstall = Some(UninstallJob {
            app: InstalledApp {
                name: "Zzq".into(),
                removable: true,
                ..Default::default()
            },
            stage: Stage::Waiting {
                checked: Instant::now(),
                gone: None,
                process: None,
                started: Instant::now(),
                exited: None,
            },
        });
        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::F5)], |ui| app.draw(ui));
        assert!(!app.restarting && commands_rx.try_recv().is_err());

        // Allowed when idle: triggers rescan.
        app.uninstall = None;
        assert!(app.can_scan_again());
        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::F5)], |ui| app.draw(ui));
        assert!(app.restarting);
        assert!(matches!(commands_rx.try_recv(), Ok(Command::Rescan)));
    }

    #[test]
    fn keyboard_clean_confirmation_focuses_cancel_and_escape_priority() {
        let (mut app, _rx) = keyboard_test_app();
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let _ = run_keyboard_frame(&ctx, vec![], |ui| app.draw(ui));

        // Tab to the WATER-filled Clean button (identified by its 44 px button height).
        let mut found_clean = false;
        for _ in 0..12 {
            let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Tab)], |ui| app.draw(ui));
            let out = run_keyboard_frame(&ctx, vec![], |ui| app.draw(ui));
            if focus_strokes(&out.shapes)
                .iter()
                .any(|(r, s)| r.height() == 44.0 && s.color == SHALLOWS)
            {
                found_clean = true;
                break;
            }
        }
        assert!(
            found_clean,
            "Tab must reach Clean with a visible focus ring"
        );

        // First Enter enters CleanState::Confirm and moves focus to Cancel.
        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Enter)], |ui| app.draw(ui));
        assert!(matches!(app.clean_state, CleanState::Confirm));

        // Confirmation frame paints SHALLOWS focus ring on Cancel (not FOAM on Clean).
        let confirm_out = run_keyboard_frame(&ctx, vec![], |ui| app.draw(ui));
        let confirm_rings = focus_strokes(&confirm_out.shapes);
        assert_eq!(
            confirm_rings.len(),
            1,
            "Cancel must hold focus: {confirm_rings:?}"
        );
        assert_eq!(confirm_rings[0].1, Stroke::new(2.0, SHALLOWS));

        // Immediate second Enter hits Cancel rather than confirming deletion.
        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Enter)], |ui| app.draw(ui));
        assert!(
            matches!(app.clean_state, CleanState::Idle),
            "double-tap Enter must cancel, never start cleaning"
        );

        // Verify Escape priority order: Confirm -> non-busy uninstall -> open_row -> directions -> open_folder.
        app.clean_state = CleanState::Confirm;
        app.uninstall = Some(UninstallJob {
            app: InstalledApp {
                name: "Zzq".into(),
                removable: true,
                ..Default::default()
            },
            stage: Stage::Ask,
        });
        app.open_row = Some(0);
        app.directions = Some("powercfg /h off");
        app.open_folder = vec!["Users".into()];

        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Escape)], |ui| app.draw(ui));
        assert!(matches!(app.clean_state, CleanState::Idle));
        assert!(
            app.uninstall.is_some()
                && app.open_row == Some(0)
                && app.directions.is_some()
                && !app.open_folder.is_empty()
        );

        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Escape)], |ui| app.draw(ui));
        assert!(app.uninstall.is_none());
        assert!(app.open_row == Some(0) && app.directions.is_some() && !app.open_folder.is_empty());

        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Escape)], |ui| app.draw(ui));
        assert!(app.open_row.is_none());
        assert!(app.directions.is_some() && !app.open_folder.is_empty());

        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Escape)], |ui| app.draw(ui));
        assert!(app.directions.is_none());
        assert!(!app.open_folder.is_empty());

        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Escape)], |ui| app.draw(ui));
        assert!(app.open_folder.is_empty());

        // Busy uninstall must not be dismissed by Escape.
        app.uninstall = Some(UninstallJob {
            app: InstalledApp {
                name: "Zzq".into(),
                removable: true,
                ..Default::default()
            },
            stage: Stage::Waiting {
                checked: Instant::now(),
                gone: None,
                process: None,
                started: Instant::now(),
                exited: None,
            },
        });
        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Escape)], |ui| app.draw(ui));
        assert!(
            app.uninstall.is_some(),
            "Escape must not dismiss a busy uninstall"
        );
    }

    #[test]
    fn idle_window_requests_zero_repaints() {
        let (mut app, _rx) = keyboard_test_app();
        let ctx = egui::Context::default();
        setup_style(&ctx);
        // Settle initial egui ScrollArea layout.
        for _ in 0..4 {
            let _ = run_keyboard_frame(&ctx, vec![], |ui| app.draw(ui));
        }
        let out = run_keyboard_frame(&ctx, vec![], |ui| app.draw(ui));
        assert!(
            out.viewport_output
                .values()
                .all(|v| v.repaint_delay == Duration::MAX),
            "idle frame must not schedule repaints: {:?}",
            out.viewport_output
                .values()
                .map(|v| v.repaint_delay)
                .collect::<Vec<_>>()
        );

        // Moving keyboard focus with Tab settles back to zero idle repaints.
        let _ = run_keyboard_frame(&ctx, vec![key_event(egui::Key::Tab)], |ui| app.draw(ui));
        for _ in 0..3 {
            let _ = run_keyboard_frame(&ctx, vec![], |ui| app.draw(ui));
        }
        let out_focused = run_keyboard_frame(&ctx, vec![], |ui| app.draw(ui));
        assert!(
            out_focused
                .viewport_output
                .values()
                .all(|v| v.repaint_delay == Duration::MAX),
            "focused idle frame must not schedule repaints: {:?}",
            out_focused
                .viewport_output
                .values()
                .map(|v| v.repaint_delay)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn pre_clean_receipt_warns_to_close_known_chromium_apps() {
        let mut chrome = crate::clean::tests::finding_for(
            vec![PathBuf::from(
                r"C:\Users\zzq\AppData\Local\Google\Chrome\User Data\Default\Cache",
            )],
            "chromium",
        );
        chrome.app = "Google Chrome".into();
        chrome.bytes = 1_000;
        let chrome_receipt =
            painted(|ui| receipt(ui, &chrome, 1_000, 0, false, &mut Clicks::default()));
        assert!(
            chrome_receipt
                .iter()
                .any(|t| t
                    == "Close Google Chrome first: Mopper won't clean this while it's running."),
            "{chrome_receipt:?}"
        );

        let mut discord = crate::clean::tests::finding_for(
            vec![PathBuf::from(r"C:\Users\zzq\AppData\Local\Discord\Cache")],
            "chromium",
        );
        discord.app = "Discord".into();
        discord.bytes = 1_000;
        let discord_receipt =
            painted(|ui| receipt(ui, &discord, 1_000, 0, false, &mut Clicks::default()));
        assert!(
            discord_receipt
                .iter()
                .any(|t| t == "Close Discord first: Mopper won't clean this while it's running."),
            "{discord_receipt:?}"
        );

        let mut unknown = crate::clean::tests::finding_for(
            vec![PathBuf::from(r"C:\Users\zzq\AppData\Local\CustomApp\Cache")],
            "chromium-layout",
        );
        unknown.app = "CustomApp".into();
        unknown.bytes = 1_000;
        let unknown_receipt =
            painted(|ui| receipt(ui, &unknown, 1_000, 0, false, &mut Clicks::default()));
        assert!(
            !unknown_receipt
                .iter()
                .any(|t| t.starts_with("Close ") && t.contains("first:")),
            "{unknown_receipt:?}"
        );

        let mut firefox = crate::clean::tests::finding_for(
            vec![PathBuf::from(
                r"C:\Users\zzq\AppData\Local\Mozilla\Firefox\Profiles\p\cache2",
            )],
            "firefox",
        );
        firefox.bytes = 1_000;
        let firefox_receipt =
            painted(|ui| receipt(ui, &firefox, 1_000, 0, false, &mut Clicks::default()));
        assert!(
            firefox_receipt
                .iter()
                .any(|t| t
                    == "Close Mozilla Firefox first: Mopper won't clean this while it's running."),
            "{firefox_receipt:?}"
        );
    }

    #[test]
    fn collapsed_row_line_names_running_app_on_refusal() {
        let f = crate::clean::tests::finding_for(
            vec![PathBuf::from(
                r"C:\Users\zzq\AppData\Local\Google\Chrome\User Data\Default\Cache",
            )],
            "chromium",
        );
        let app_running = Err(CleanError::Refused(crate::clean::Refused::AppRunning {
            app: "Google Chrome".into(),
            exe: "chrome.exe".into(),
        }));
        assert_eq!(
            row_line(&f, Some(&app_running), None),
            "Not cleaned: Google Chrome is running. Open to try again."
        );

        let running_inside = Err(CleanError::Refused(crate::clean::Refused::RunningInside(
            "qzxtool.exe".into(),
        )));
        assert_eq!(
            row_line(&f, Some(&running_inside), None),
            "Not cleaned: qzxtool.exe is running from this folder. Open to try again."
        );

        let other_refusal = Err(CleanError::Refused(crate::clean::Refused::FolderChanged(
            PathBuf::from(r"C:\missing"),
        )));
        assert_eq!(
            row_line(&f, Some(&other_refusal), None),
            "Not cleaned. Open for why."
        );

        let spawn_err = Err(CleanError::SpawnFailed("os error 12".into()));
        assert_eq!(
            row_line(&f, Some(&spawn_err), None),
            "Not cleaned. Open for why."
        );
    }

    /// Tests that start a fake `chrome.exe` and tests that need no Chrome
    /// running share the real process list; this keeps them from overlapping.
    static CHROME_PROCESS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn inline_try_again_retries_single_refused_row_in_place() {
        let _chrome_guard = CHROME_PROCESS.lock().unwrap_or_else(|e| e.into_inner());
        let (base, dirs, ex) = setup("ui-inline-retry");
        let chrome_profile = dirs
            .local_appdata
            .as_ref()
            .unwrap()
            .join("Google")
            .join("Chrome")
            .join("User Data")
            .join("Default");
        let chrome_cache = chrome_profile.join("Cache");
        std::fs::create_dir_all(chrome_profile.join("GPUCache")).unwrap();
        write(&chrome_cache.join("data_0"), 200);
        fs_write(&ex.join("thumbcache_32.db"), 300);
        settle();

        let mut chrome = crate::clean::tests::finding_for(vec![chrome_cache.clone()], "chromium");
        chrome.app = "Google Chrome".into();
        chrome.title = "Google Chrome cache".into();
        chrome.bytes = 200;
        chrome.files = 1;
        chrome.measured_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let thumbs = scanned(vec![ex.clone()]);

        let mut app = app_with(dirs, base.clone(), chrome);
        app.checked.push(true);
        app.outcome.push(None);
        app.order[thumbs.group as usize].push(app.findings.len());
        app.findings.push(thumbs);
        // Only clean row 0 initially; row 1 stays checked to prove inline retry touches only row 0.
        app.checked = vec![true, false];

        let child = crate::clean::tests::run_as(&base.join("bin"), "chrome.exe");
        clean_now(&mut app);
        assert!(
            matches!(
                &app.outcome[0],
                Some(Err(CleanError::Refused(crate::clean::Refused::AppRunning { app, exe })))
                    if app == "Google Chrome" && exe.eq_ignore_ascii_case("chrome.exe")
            ),
            "{:?}",
            app.outcome[0]
        );
        assert!(app.checked[0], "refused row stays checked");
        assert!(chrome_cache.join("data_0").exists());
        assert_eq!(
            row_line(&app.findings[0], app.outcome[0].as_ref(), None),
            "Not cleaned: Google Chrome is running. Open to try again."
        );

        app.open_row = Some(0);
        app.checked[1] = true;
        let refused_receipt = painted(|ui| {
            what_happened(
                ui,
                0,
                app.outcome[0].as_ref().unwrap(),
                "C:",
                true,
                true,
                &mut Clicks::default(),
            )
        });
        assert!(
            refused_receipt.iter().any(|t| t == "Nothing was cleaned"),
            "{refused_receipt:?}"
        );
        assert!(
            refused_receipt.iter().any(|t| t == "Try again"),
            "{refused_receipt:?}"
        );

        // Non-running refusals omit Try again; RunningInside includes it.
        let other = Err(CleanError::Refused(crate::clean::Refused::FolderChanged(
            chrome_cache.clone(),
        )));
        let other_receipt =
            painted(|ui| what_happened(ui, 0, &other, "C:", true, true, &mut Clicks::default()));
        assert!(
            !other_receipt.iter().any(|t| t == "Try again"),
            "{other_receipt:?}"
        );
        let inside = Err(CleanError::Refused(crate::clean::Refused::RunningInside(
            "qzxtool.exe".into(),
        )));
        let inside_receipt =
            painted(|ui| what_happened(ui, 0, &inside, "C:", true, true, &mut Clicks::default()));
        assert!(
            inside_receipt.iter().any(|t| t == "Try again"),
            "{inside_receipt:?}"
        );

        // Ignored while another clean confirmation is active.
        app.clean_state = CleanState::Confirm;
        app.apply(Clicks {
            retry_clean: Some(0),
            ..Default::default()
        });
        assert!(matches!(app.clean_state, CleanState::Confirm));
        app.clean_state = CleanState::Idle;

        // Clicking Try again while Chrome is still running refuses again and keeps the row open.
        app.apply(Clicks {
            retry_clean: Some(0),
            ..Default::default()
        });
        assert!(matches!(app.clean_state, CleanState::Confirm));
        assert_eq!(app.cleanable_selection(), vec![0]);
        assert!(chrome_cache.join("data_0").exists());
        app.apply(Clicks {
            clean: Some(CleanClick::Confirm),
            ..Default::default()
        });
        let start = Instant::now();
        while !matches!(&app.clean_state, CleanState::Running { handle, .. } if handle.as_ref().is_some_and(|h| h.is_finished()))
        {
            assert!(
                matches!(app.clean_state, CleanState::Running { .. }),
                "inline retry didn't start"
            );
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "cleaner never finished"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        app.finish_cleaning();
        assert!(matches!(
            &app.outcome[0],
            Some(Err(CleanError::Refused(
                crate::clean::Refused::AppRunning { .. }
            )))
        ));
        assert_eq!(app.open_row, Some(0));
        assert!(app.checked[0]);
        assert!(
            app.outcome[1].is_none() && ex.join("thumbcache_32.db").exists(),
            "other checked row must not be cleaned"
        );

        // Close Chrome, then click Try again: single row cleans in place.
        crate::clean::tests::stop(child);
        let start = Instant::now();
        while platform::running_processes()
            .unwrap()
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case("chrome.exe"))
        {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "chrome.exe did not exit"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        app.apply(Clicks {
            retry_clean: Some(0),
            ..Default::default()
        });
        assert!(matches!(app.clean_state, CleanState::Confirm));
        assert_eq!(app.cleanable_selection(), vec![0]);
        assert!(chrome_cache.join("data_0").exists());
        app.apply(Clicks {
            clean: Some(CleanClick::Confirm),
            ..Default::default()
        });
        let start = Instant::now();
        while !matches!(&app.clean_state, CleanState::Running { handle, .. } if handle.as_ref().is_some_and(|h| h.is_finished()))
        {
            assert!(
                matches!(app.clean_state, CleanState::Running { .. }),
                "inline retry didn't start after closing app"
            );
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "cleaner never finished"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        app.finish_cleaning();

        let receipt_after = painted(|ui| {
            what_happened(
                ui,
                0,
                app.outcome[0].as_ref().unwrap(),
                "C:",
                true,
                true,
                &mut Clicks::default(),
            )
        });
        assert!(
            matches!(&app.outcome[0], Some(Ok(r)) if r.deleted.files == 1 && r.deleted.bytes == 200),
            "{:?}",
            app.outcome[0]
        );
        assert!(!chrome_cache.join("data_0").exists());
        assert!(!app.checked[0]);
        assert!(
            app.outcome[1].is_none() && ex.join("thumbcache_32.db").exists(),
            "other checked row stays untouched"
        );
        assert!(
            receipt_after.iter().any(|t| t == "What happened"),
            "{receipt_after:?}"
        );
        assert!(
            !receipt_after.iter().any(|t| t == "Try again"),
            "{receipt_after:?}"
        );

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn fonts_prefer_segoe_ui_variable_with_optical_axes() {
        let dir = std::env::temp_dir().join(format!("mopper-fonts-var-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SegUIVar.ttf"), b"var-font-bytes").unwrap();
        std::fs::write(dir.join("segoeui.ttf"), b"legacy-regular").unwrap();
        std::fs::write(dir.join("seguisb.ttf"), b"legacy-semi").unwrap();

        let defs = build_fonts(Some(&dir));
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(defs.families[&FontFamily::Proportional][0], "segoe-var-reg");
        assert_eq!(defs.families[&semi()][0], "segoe-var-semi");
        assert_eq!(defs.families[&display()][0], "segoe-var-display");
        assert!(!defs.font_data.contains_key("segoe"));
        assert!(!defs.font_data.contains_key("segoe-semi"));

        let reg = &defs.font_data["segoe-var-reg"];
        let sem = &defs.font_data["segoe-var-semi"];
        let disp = &defs.font_data["segoe-var-display"];
        // Single file read shared across all three faces via FontData::font Arc.
        assert!(Arc::ptr_eq(&reg.font, &sem.font));
        assert!(Arc::ptr_eq(&reg.font, &disp.font));
        assert_eq!(
            reg.tweak.coords,
            VariationCoords::new([(b"wght", 400.0), (b"opsz", 10.5)])
        );
        assert_eq!(
            sem.tweak.coords,
            VariationCoords::new([(b"wght", 600.0), (b"opsz", 10.5)])
        );
        assert_eq!(
            disp.tweak.coords,
            VariationCoords::new([(b"wght", 600.0), (b"opsz", 36.0)])
        );
    }

    #[test]
    fn fonts_fall_back_to_legacy_segoe_and_egui_defaults() {
        let dir =
            std::env::temp_dir().join(format!("mopper-fonts-fallback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Empty dir -> egui defaults on all three families.
        let empty_defs = build_fonts(Some(&dir));
        let default_prop = FontDefinitions::default().families[&FontFamily::Proportional].clone();
        assert_eq!(empty_defs.families[&FontFamily::Proportional], default_prop);
        assert_eq!(empty_defs.families[&semi()], default_prop);
        assert_eq!(empty_defs.families[&display()], default_prop);

        // None -> egui defaults on all three families.
        let none_defs = build_fonts(None);
        assert_eq!(none_defs.families[&FontFamily::Proportional], default_prop);
        assert_eq!(none_defs.families[&semi()], default_prop);
        assert_eq!(none_defs.families[&display()], default_prop);

        // Windows 10 (no SegUIVar.ttf, legacy segoeui.ttf + seguisb.ttf present).
        std::fs::write(dir.join("segoeui.ttf"), b"legacy-regular").unwrap();
        std::fs::write(dir.join("seguisb.ttf"), b"legacy-semi").unwrap();
        let win10 = build_fonts(Some(&dir));
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(win10.families[&FontFamily::Proportional][0], "segoe");
        assert_eq!(win10.families[&semi()][0], "segoe-semi");
        assert_eq!(win10.families[&semi()][1], "segoe");
        assert_eq!(win10.families[&display()][0], "segoe-semi");
        assert!(!win10.font_data.contains_key("segoe-var-reg"));
    }

    #[test]
    fn two_tone_uses_semibold_primary_and_regular_secondary() {
        let job = two_tone("What grew", " · since Nov 27", 15.0, 13.0);
        assert_eq!(job.sections.len(), 2);
        assert_eq!(job.sections[0].format.font_id, FontId::new(15.0, semi()));
        assert_eq!(job.sections[1].format.font_id, FontId::proportional(13.0));
    }

    #[test]
    fn paint_tabular_keeps_constant_width_for_equal_length_digits() {
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0))),
            ..Default::default()
        };
        let mut rects = Vec::new();
        let mut out = ctx.run_ui(input, |ui| {
            let p = ui.painter();
            let anchor = Pos2::new(400.0, 50.0);
            let font15 = FontId::new(15.0, semi());
            let font13 = FontId::proportional(13.0);
            for s in ["11.1 GB", "88.8 GB", "00.0 GB", "47.9 GB"] {
                rects.push(paint_tabular(
                    p,
                    anchor,
                    Align2::RIGHT_CENTER,
                    s,
                    font15.clone(),
                    FOAM,
                ));
            }
            for s in [
                "111,111 files · 11 s",
                "888,888 files · 88 s",
                "938,255 files · 62 s",
            ] {
                rects.push(paint_tabular(
                    p,
                    anchor,
                    Align2::RIGHT_CENTER,
                    s,
                    font13.clone(),
                    MIST,
                ));
            }
            for s in ["≥\u{a0}11.1 GB", "≥\u{a0}88.8 GB"] {
                rects.push(paint_tabular(
                    p,
                    anchor,
                    Align2::RIGHT_CENTER,
                    s,
                    font13.clone(),
                    MIST,
                ));
            }
            for s in ["111", "888"] {
                rects.push(paint_tabular(
                    p,
                    anchor,
                    Align2::RIGHT_CENTER,
                    s,
                    font13.clone(),
                    MIST,
                ));
            }
        });
        out.textures_delta.clear();

        let assert_same = |slice: &[Rect], label: &str| {
            let first = slice[0];
            for (i, r) in slice.iter().enumerate().skip(1) {
                assert!(
                    (r.width() - first.width()).abs() < 1e-3,
                    "{label}[{i}] width {} != {}",
                    r.width(),
                    first.width()
                );
                assert!(
                    (r.min.x - first.min.x).abs() < 1e-3,
                    "{label}[{i}] min.x {} != {}",
                    r.min.x,
                    first.min.x
                );
            }
        };
        assert_same(&rects[0..4], "size_text");
        assert_same(&rects[4..7], "status_line");
        assert_same(&rects[7..9], "partial_folder_size");
        assert_same(&rects[9..11], "trailing_digits");

        // Verify decimal point and unit glyphs share exact x-positions across stacked sizes.
        let mut shapes_by_text: Vec<Vec<(char, f32)>> = Vec::new();
        for c in &out.shapes {
            if let egui::Shape::Text(t) = &c.shape {
                let text = t.galley.text();
                if text == "11.1 GB" || text == "88.8 GB" {
                    let glyphs = t.galley.rows[0]
                        .glyphs
                        .iter()
                        .map(|g| (g.chr, t.pos.x + g.pos.x))
                        .collect();
                    shapes_by_text.push(glyphs);
                }
            }
        }
        assert_eq!(shapes_by_text.len(), 2);
        let glyph_x =
            |glyphs: &[(char, f32)], ch: char| glyphs.iter().find(|(c, _)| *c == ch).unwrap().1;
        assert!((glyph_x(&shapes_by_text[0], '.') - glyph_x(&shapes_by_text[1], '.')).abs() < 1e-3);
        assert!((glyph_x(&shapes_by_text[0], 'G') - glyph_x(&shapes_by_text[1], 'G')).abs() < 1e-3);
        assert!((glyph_x(&shapes_by_text[0], 'B') - glyph_x(&shapes_by_text[1], 'B')).abs() < 1e-3);

        // Verify Scan again does not shift horizontally in header() as counter digits change.
        let scan_again_x = |files: u64, secs: f32| {
            let (mut app, _tx) = bare_app(KnownDirs::default());
            app.scans_running = 0;
            app.drives.push(DriveState {
                info: test_drive(Path::new("C:\\")),
                tree: DirNode {
                    files,
                    ..Default::default()
                },
                root_files: vec![],
                status: DriveStatus::Done(secs),
                denied: vec![],
            });
            let ctx = egui::Context::default();
            setup_style(&ctx);
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 48.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.header(ui, &mut Clicks::default()));
            out.textures_delta.clear();
            out.shapes
                .iter()
                .find_map(|c| match &c.shape {
                    egui::Shape::Text(t) if t.galley.text() == "Scan again" => Some(t.pos.x),
                    _ => None,
                })
                .expect("Scan again link painted")
        };
        assert!((scan_again_x(111_111, 11.0) - scan_again_x(888_888, 88.0)).abs() < 1e-3);
    }

    #[test]
    fn tabular_digit_widths_cache_reuses_entry_across_repeated_calls() {
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0))),
            ..Default::default()
        };
        let font15 = FontId::new(15.0, semi());
        let font13 = FontId::proportional(13.0);

        let mut measured15 = None;
        let mut repeated15 = None;
        let mut measured13 = None;
        let mut baseline_w = 0.0;
        let mut sentinel_w = 0.0;

        let mut out = ctx.run_ui(input, |ui| {
            let p = ui.painter();
            let ppp = ui.ctx().pixels_per_point();
            let key15 = tabular_digit_widths_key(&font15, ppp);
            let key13 = tabular_digit_widths_key(&font13, ppp);
            assert_ne!(key15, key13);
            assert!(ui
                .ctx()
                .data(|d| d.get_temp::<([f32; 10], f32)>(key15))
                .is_none());

            // First call populates the cache for font15.
            baseline_w = layout_tabular(p, "12", font15.clone(), FOAM).size().x;
            let first = ui
                .ctx()
                .data(|d| d.get_temp::<([f32; 10], f32)>(key15))
                .expect("cache populated on first call");
            assert!(first.0.iter().all(|&w| w > 0.0));
            assert!((first.1 - first.0.iter().copied().fold(0.0f32, f32::max)).abs() < 1e-6);
            measured15 = Some(first);

            // Second call returns the exact same cached values.
            repeated15 = Some(tabular_digit_widths(p, &font15));
            measured13 = Some(tabular_digit_widths(p, &font13));

            // Mutate the cached entry with a wider cell_w and confirm layout_tabular reads
            // directly from the cache instead of recomputing.
            let sentinel = (first.0, first.1 + 10.0);
            ui.ctx().data_mut(|d| d.insert_temp(key15, sentinel));
            sentinel_w = layout_tabular(p, "12", font15.clone(), MIST).size().x;
            assert_eq!(
                ui.ctx().data(|d| d.get_temp::<([f32; 10], f32)>(key15)),
                Some(sentinel)
            );
        });
        out.textures_delta.clear();

        assert_eq!(measured15, repeated15);
        assert!(measured13.is_some());
        assert!(
            (sentinel_w - (baseline_w + 20.0)).abs() < 1e-2,
            "expected cached sentinel cell_w (+10px per digit = +20px for 2 digits), got baseline={baseline_w} sentinel={sentinel_w}"
        );
    }

    #[test]
    fn tabular_digit_widths_cache_invalidates_when_pixels_per_point_changes() {
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let font = FontId::new(15.0, semi());

        let run_at_ppp = |ppp: f32, f: &mut dyn FnMut(&mut Ui)| {
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0))),
                ..Default::default()
            };
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(ppp);
            let mut out = ctx.run_ui(input, |ui| f(ui));
            out.textures_delta.clear();
        };

        let key_1x = tabular_digit_widths_key(&font, 1.0);
        let key_2x = tabular_digit_widths_key(&font, 2.0);
        assert_ne!(key_1x, key_2x);

        let sentinel_1x = ([1.0f32; 10], 99.0f32);
        let mut width_1x = 0.0;
        let mut width_2x_a = 0.0;
        let mut width_2x_b = 0.0;

        run_at_ppp(1.0, &mut |ui| {
            assert!((ui.ctx().pixels_per_point() - 1.0).abs() < 1e-6);
            ui.ctx().data_mut(|d| d.insert_temp(key_1x, sentinel_1x));
            width_1x = layout_tabular(ui.painter(), "11.1 GB", font.clone(), FOAM)
                .size()
                .x;
        });

        run_at_ppp(2.0, &mut |ui| {
            assert!((ui.ctx().pixels_per_point() - 2.0).abs() < 1e-6);
            assert!(ui
                .ctx()
                .data(|d| d.get_temp::<([f32; 10], f32)>(key_2x))
                .is_none());
            width_2x_a = layout_tabular(ui.painter(), "11.1 GB", font.clone(), FOAM)
                .size()
                .x;
            width_2x_b = layout_tabular(ui.painter(), "88.8 GB", font.clone(), FOAM)
                .size()
                .x;
            let entry_2x = ui
                .ctx()
                .data(|d| d.get_temp::<([f32; 10], f32)>(key_2x))
                .expect("2.0x DPI populated its own cache entry");
            assert!(
                (entry_2x.1 - sentinel_1x.1).abs() > 1.0,
                "2.0x DPI must not reuse stale 1.0x sentinel width"
            );
        });

        assert!(
            width_1x > width_2x_a + 100.0,
            "1.0x frame used sentinel width ({width_1x}) while 2.0x recomputed real width ({width_2x_a})"
        );
        assert!(
            (width_2x_a - width_2x_b).abs() < 1e-3,
            "tabular alignment must stay constant at 2.0x DPI: {width_2x_a} vs {width_2x_b}"
        );
    }

    #[test]
    fn layout_tabular_cached_matches_uncached_over_300_cells() {
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0))),
            ..Default::default()
        };
        let font = FontId::new(15.0, semi());
        let cells: Vec<String> = (0..300)
            .map(|i| format!("{}.{} GB", (i * 7) % 100, i % 10))
            .collect();

        let mut cached_elapsed = Duration::ZERO;
        let mut uncached_elapsed = Duration::ZERO;

        let mut out = ctx.run_ui(input, |ui| {
            let p = ui.painter();
            // Warm up font atlas and egui's GalleyCache for the 300 cell strings so both
            // paths measure steady-state per-frame layout work on equal footing.
            for s in &cells {
                let _ = layout_tabular(p, s, font.clone(), FOAM);
            }

            let t0 = Instant::now();
            let mut cached_sum = 0.0f32;
            for s in &cells {
                cached_sum += layout_tabular(p, s, font.clone(), FOAM).size().x;
            }
            cached_elapsed = t0.elapsed();

            let key = tabular_digit_widths_key(&font, ui.ctx().pixels_per_point());
            let t1 = Instant::now();
            let mut uncached_sum = 0.0f32;
            for s in &cells {
                ui.ctx()
                    .data_mut(|d| d.remove_temp::<([f32; 10], f32)>(key));
                uncached_sum += layout_tabular(p, s, font.clone(), FOAM).size().x;
            }
            uncached_elapsed = t1.elapsed();

            assert!((cached_sum - uncached_sum).abs() < 1e-2);
        });
        out.textures_delta.clear();

        let speedup = uncached_elapsed.as_secs_f64() / cached_elapsed.as_secs_f64().max(1e-9);
        eprintln!(
            "TABULAR CACHE (300 cells): cached={cached_elapsed:?} uncached={uncached_elapsed:?} speedup={speedup:.1}x"
        );
        // Timing is printed, not asserted: wall-clock comparisons are flaky on
        // shared CI runners. The width check above guards correctness.
    }

    /// Like `painted`, but at a specific viewport width.
    fn painted_at(width: f32, draw: impl FnMut(&mut Ui)) -> Vec<String> {
        fn texts(s: &egui::Shape, out: &mut Vec<String>) {
            match s {
                egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
                _ => {}
            }
        }
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 1200.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, draw);
        out.textures_delta.clear();
        let mut v = Vec::new();
        out.shapes.iter().for_each(|c| texts(&c.shape, &mut v));
        v.into_iter().map(|t| sp(&t)).collect()
    }

    /// Finds the painted text `target` on frame 1 and clicks its center across
    /// frames 2–3, returning the `Clicks` collected on the release frame.
    fn click_text(width: f32, target: &str, mut draw: impl FnMut(&mut Ui, &mut Clicks)) -> Clicks {
        fn find(s: &egui::Shape, target: &str) -> Option<Pos2> {
            match s {
                egui::Shape::Text(t) if sp(t.galley.text()) == target => {
                    Some(t.pos + t.galley.size() / 2.0)
                }
                egui::Shape::Vec(v) => v.iter().find_map(|s| find(s, target)),
                _ => None,
            }
        }
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let screen = Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 1200.0)));
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: screen,
                ..Default::default()
            },
            |ui| {
                draw(ui, &mut Clicks::default());
            },
        );
        out.textures_delta.clear();
        let pos = out
            .shapes
            .iter()
            .find_map(|c| find(&c.shape, target))
            .unwrap_or_else(|| panic!("text {target:?} not painted"));
        let press = egui::RawInput {
            screen_rect: screen,
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let mut out = ctx.run_ui(press, |ui| {
            draw(ui, &mut Clicks::default());
        });
        out.textures_delta.clear();
        let release = egui::RawInput {
            screen_rect: screen,
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let mut clicks = Clicks::default();
        let mut out = ctx.run_ui(release, |ui| {
            draw(ui, &mut clicks);
        });
        out.textures_delta.clear();
        clicks
    }

    /// Post-recycle surfaces (dock, expanded row receipt, uninstall leftover
    /// panel) render Open Recycle Bin and wire clicks to WinTool::RecycleBin,
    /// while omitting it whenever nothing was recycled.
    #[test]
    fn open_recycle_bin_actions_wire_clicks_and_omit_when_nothing_recycled() {
        let (mut app, _tx) = bare_app(KnownDirs::default());
        let mut d = test_drive(std::path::Path::new(r"C:\"));
        d.free = 142 * (1 << 30);
        app.drives.push(DriveState {
            info: d,
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(0.0),
            denied: vec![],
        });
        app.scans_running = 0;

        // 1. Dock: shown and clickable when recycled > 0.
        app.last_clean = Some(Cleaned {
            drive: 0,
            deleted: 0,
            recycled: 1_200_000_000,
            ..Default::default()
        });
        let clicks = click_text(1280.0, "Open Recycle Bin", |ui, c| app.dock(ui, c));
        assert_eq!(clicks.tool, Some(WinTool::RecycleBin));

        // Dock: omitted while confirming even if last_clean recycled files.
        app.clean_state = CleanState::Confirm;
        let confirming = painted_at(1280.0, |ui| app.dock(ui, &mut Clicks::default()));
        assert!(
            !confirming.iter().any(|t| t == "Open Recycle Bin"),
            "{confirming:?}"
        );
        app.clean_state = CleanState::Idle;

        // Dock: omitted for permanent-only clean (recycled == 0).
        app.last_clean = Some(Cleaned {
            drive: 0,
            deleted: 440_000_000,
            recycled: 0,
            ..Default::default()
        });
        let perm_only = painted_at(1280.0, |ui| app.dock(ui, &mut Clicks::default()));
        assert!(
            !perm_only.iter().any(|t| t == "Open Recycle Bin"),
            "{perm_only:?}"
        );

        // 2. what_happened: shown and clickable when !r.recycled.is_empty().
        let mut rec_receipt = Receipt {
            measured: 1_200_000_000,
            ..Default::default()
        };
        rec_receipt
            .recycled
            .add_many("OldApp".into(), 1_200_000_000, 184);
        let ok_rec = Ok(rec_receipt);
        let clicks = click_text(1280.0, "Open Recycle Bin", |ui, c| {
            what_happened(ui, 0, &ok_rec, "C:", true, true, c)
        });
        assert_eq!(clicks.tool, Some(WinTool::RecycleBin));

        // what_happened: omitted for permanent-only receipt and Err receipt.
        let mut del_receipt = Receipt {
            measured: 500,
            ..Default::default()
        };
        del_receipt.deleted.add("thumbcache_32.db".into(), 500);
        let ok_del = Ok(del_receipt);
        let perm_receipt = painted_at(1280.0, |ui| {
            what_happened(ui, 0, &ok_del, "C:", true, true, &mut Clicks::default())
        });
        assert!(
            !perm_receipt.iter().any(|t| t == "Open Recycle Bin"),
            "{perm_receipt:?}"
        );
        let err_outcome: Result<Receipt, CleanError> =
            Err(CleanError::Refused(crate::clean::Refused::AppRunning {
                app: "Google Chrome".into(),
                exe: "chrome.exe".into(),
            }));
        let err_receipt = painted_at(1280.0, |ui| {
            what_happened(
                ui,
                0,
                &err_outcome,
                "C:",
                true,
                true,
                &mut Clicks::default(),
            )
        });
        assert!(
            !err_receipt.iter().any(|t| t == "Open Recycle Bin"),
            "{err_receipt:?}"
        );

        // 3. found_panel: shown beside Close and clickable when any row recycled.
        let mut f = crate::clean::tests::finding_for(
            vec![PathBuf::from(r"C:\Users\me\AppData\Roaming\OldApp")],
            "leftover",
        );
        f.bytes = 1_200_000_000;
        app.findings.push(f);
        app.checked.push(false);
        app.outcome.push(Some(ok_rec));
        let clicks = click_text(1280.0, "Open Recycle Bin", |ui, c| {
            app.found_panel(
                ui,
                FoundView {
                    name: "OldApp",
                    rows: &[0],
                    shared: &[],
                    elsewhere: None,
                    stopped: false,
                },
                c,
            )
        });
        assert_eq!(clicks.tool, Some(WinTool::RecycleBin));

        // found_panel: omitted when rows had nothing recycled or rows is empty.
        app.outcome[0] = Some(Ok(Receipt::default()));
        let zero_panel = painted_at(1280.0, |ui| {
            app.found_panel(
                ui,
                FoundView {
                    name: "OldApp",
                    rows: &[0],
                    shared: &[],
                    elsewhere: None,
                    stopped: false,
                },
                &mut Clicks::default(),
            )
        });
        assert!(
            !zero_panel.iter().any(|t| t == "Open Recycle Bin"),
            "{zero_panel:?}"
        );
        assert!(zero_panel.iter().any(|t| t == "Close"), "{zero_panel:?}");
        let empty_panel = painted_at(1280.0, |ui| {
            app.found_panel(
                ui,
                FoundView {
                    name: "OldApp",
                    rows: &[],
                    shared: &[],
                    elsewhere: None,
                    stopped: false,
                },
                &mut Clicks::default(),
            )
        });
        assert!(
            !empty_panel.iter().any(|t| t == "Open Recycle Bin"),
            "{empty_panel:?}"
        );
        assert!(empty_panel.iter().any(|t| t == "Close"), "{empty_panel:?}");
    }

    /// On narrow windows, dock keeps Open Recycle Bin while fit_parts drops
    /// trailing secondary parts whole, and omits Open Recycle Bin once adding
    /// the third button would crowd the primary status line.
    #[test]
    fn dock_open_recycle_bin_respects_narrow_widths_and_fit_parts() {
        let (mut app, _tx) = bare_app(KnownDirs::default());
        let mut d = test_drive(std::path::Path::new(r"C:\"));
        d.free = 142 * (1 << 30);
        app.drives.push(DriveState {
            info: d,
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(0.0),
            denied: vec![],
        });
        app.scans_running = 0;
        app.last_clean = Some(Cleaned {
            drive: 0,
            deleted: 0,
            recycled: 1_288_490_189,
            ..Default::default()
        });

        let wide = painted_at(1280.0, |ui| app.dock(ui, &mut Clicks::default()));
        assert!(wide.iter().any(|t| t == "Open Recycle Bin"), "{wide:?}");
        assert!(wide.iter().any(|t| t == "Scan again"), "{wide:?}");
        assert!(
            wide.iter().any(|t| t == "Moved 1.20 GB to the Recycle Bin"),
            "{wide:?}"
        );
        assert!(
            wide.iter()
                .any(|t| t.contains("empty the Bin to free the rest")),
            "{wide:?}"
        );

        // Sweep from wide to narrow so font metric differences between Linux
        // and Windows (Segoe UI) never make the test brittle: there must be a
        // medium-narrow width where Open Recycle Bin still fits while fit_parts
        // drops the trailing Bin hint whole, and a narrow width where Open
        // Recycle Bin is omitted so it never crowds the primary status line.
        let mut saw_dropped_hint_with_btn = false;
        let mut saw_omitted_btn = false;
        for w in (500..=1100).step_by(20) {
            let texts = painted_at(w as f32, |ui| app.dock(ui, &mut Clicks::default()));
            let has_btn = texts.iter().any(|t| t == "Open Recycle Bin");
            let has_scan = texts.iter().any(|t| t == "Scan again");
            let has_primary_full = texts
                .iter()
                .any(|t| t == "Moved 1.20 GB to the Recycle Bin");
            let has_primary = has_primary_full
                || texts
                    .iter()
                    .any(|t| t == "Recycled 1.20 GB on C:" || t == "Recycled 1.20 GB");
            let has_free = texts
                .iter()
                .any(|t| t.starts_with("C: now has 142 GB free"));
            let has_hint = texts
                .iter()
                .any(|t| t.contains("empty the Bin to free the rest"));
            assert!(has_scan && has_primary && has_free, "width {w}: {texts:?}");
            if has_btn {
                assert!(
                    has_primary_full,
                    "Open Recycle Bin must not crowd full primary at width {w}: {texts:?}"
                );
            }
            if has_btn && !has_hint {
                assert!(
                    texts.iter().any(|t| t == "C: now has 142 GB free"),
                    "trailing part must drop whole at width {w}: {texts:?}"
                );
                saw_dropped_hint_with_btn = true;
            }
            if !has_btn {
                saw_omitted_btn = true;
            }
        }
        assert!(
            saw_dropped_hint_with_btn,
            "expected a width where Open Recycle Bin fits and fit_parts drops the trailing hint"
        );
        assert!(
            saw_omitted_btn,
            "expected a narrow width where Open Recycle Bin is omitted"
        );
    }

    fn bench_app() -> MopperApp {
        let c_root = PathBuf::from(r"C:\");
        let d_root = PathBuf::from(r"D:\");
        let dirs = KnownDirs {
            appdata: Some(c_root.join("AppData").join("Roaming")),
            local_appdata: Some(c_root.join("AppData").join("Local")),
            programdata: Some(c_root.join("ProgramData")),
            userprofile: Some(c_root.join("Users").join("zzq")),
            ..Default::default()
        };
        let (mut app, tx) = bare_app(dirs);
        let c_drive = test_drive(&c_root);
        let d_drive = test_drive(&d_root);
        tx.send(ScanEvent::Drives(vec![c_drive, d_drive])).unwrap();

        let apps: Vec<InstalledApp> = (0..600)
            .map(|i| InstalledApp {
                name: format!("Installed Application {i:03}"),
                publisher: format!("Publisher Studio {i:03}"),
                location: Some(
                    c_root
                        .join("Program Files")
                        .join(format!("Vendor{i:03}"))
                        .join(format!("App{i:03}")),
                ),
                source: AppSource::Programs,
                removable: true,
                ..Default::default()
            })
            .collect();
        tx.send(ScanEvent::InstalledApps(apps)).unwrap();

        let ff = crate::clean::tests::finding_for;
        for i in 0..50 {
            let root = if i % 2 == 0 { &c_root } else { &d_root };
            let mut f = if i % 3 == 0 {
                let mut lo = ff(
                    vec![root
                        .join("AppData")
                        .join("Roaming")
                        .join(format!("OldApp{i:02}"))],
                    "leftover",
                );
                lo.group = Group::Leftovers;
                lo.title = format!("Old App {i:02}");
                lo
            } else {
                ff(
                    vec![root
                        .join("AppData")
                        .join("Local")
                        .join("Temp")
                        .join(format!("Cache{i:02}"))],
                    "user-temp",
                )
            };
            f.bytes = (i as u64 + 1) * 10 * 1024 * 1024;
            tx.send(ScanEvent::Finding(Box::new(f))).unwrap();
        }
        tx.send(ScanEvent::Done).unwrap();
        app.drain_events();

        let mut leaf = node("MysteryVendorApp", 4 * GB);
        leaf.children = vec![node("Cache", 2 * GB)];
        let mut roaming = node("Roaming", 6 * GB);
        roaming.children = vec![leaf];
        let mut appdata = node("AppData", 10 * GB);
        appdata.children = vec![roaming];
        app.drives[0].tree.children = vec![appdata];
        app.drives[0].status = DriveStatus::Done(1.0);
        app.open_folder = vec![
            "AppData".into(),
            "Roaming".into(),
            "MysteryVendorApp".into(),
        ];
        app
    }

    #[test]
    fn draw_benchmark_200_frames() {
        let mut app = bench_app();
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0))),
            ..Default::default()
        };
        // Warmup frame
        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();

        let start = Instant::now();
        let mut last_out = out;
        for _ in 0..200 {
            let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
            out.textures_delta.clear();
            last_out = out;
        }
        let elapsed = start.elapsed();
        let texts: Vec<String> = placed(&last_out).into_iter().map(|p| sp(&p.text)).collect();
        eprintln!(
            "BENCH 200 FRAMES: {:?} total ({:.3} ms/frame), {} text shapes",
            elapsed,
            elapsed.as_secs_f64() * 1000.0 / 200.0,
            texts.len()
        );
        assert!(
            texts.iter().any(|t| t.contains("MysteryVendorApp")),
            "{texts:?}"
        );
    }

    #[test]
    fn finding_drive_cache_tracks_drives_leftovers_rescan_and_fallback() {
        let (mut app, tx) = bare_app(KnownDirs::default());
        let ff = crate::clean::tests::finding_for;

        // A finding arriving before ScanEvent::Drives falls back to drive 0,
        // then recomputes once ScanEvent::Drives arrives.
        let mut early = ff(vec![PathBuf::from(r"D:\Temp\Early")], "user-temp");
        early.bytes = 100;
        tx.send(ScanEvent::Finding(Box::new(early))).unwrap();
        app.drain_events();
        assert_eq!(app.finding_drive, vec![0]);
        assert_eq!(app.finding_drive_of(0), 0);

        let c_root = PathBuf::from(r"C:\");
        let d_root = PathBuf::from(r"D:\");
        tx.send(ScanEvent::Drives(vec![
            test_drive(&c_root),
            test_drive(&d_root),
        ]))
        .unwrap();
        app.drain_events();
        assert_eq!(app.finding_drive, vec![1]);
        assert_eq!(app.finding_drive_of(0), app.drive_of(&app.findings[0]));

        // Findings across multiple drives populate finding_drive accurately.
        let mut on_c = ff(
            vec![PathBuf::from(r"C:\Users\zzq\AppData\Local\Temp")],
            "user-temp",
        );
        on_c.bytes = 250;
        let mut on_d = ff(vec![PathBuf::from(r"D:\Cache\Thumb")], "thumbnails");
        on_d.bytes = 400;
        tx.send(ScanEvent::Finding(Box::new(on_c))).unwrap();
        tx.send(ScanEvent::Finding(Box::new(on_d))).unwrap();
        tx.send(ScanEvent::Done).unwrap();
        app.drain_events();
        assert_eq!(app.finding_drive, vec![1, 0, 1]);
        for (i, f) in app.findings.iter().enumerate() {
            assert_eq!(app.finding_drive_of(i), app.drive_of(f));
        }

        // `found` appending and updating leftovers keeps finding_drive aligned.
        let app_item = InstalledApp {
            name: "OldTool".into(),
            ..Default::default()
        };
        let mut lo_d = ff(vec![PathBuf::from(r"D:\AppData\OldTool")], "leftover");
        lo_d.group = Group::Leftovers;
        lo_d.bytes = 500;
        let _ = app.found(
            &app_item,
            uninstall::Left {
                findings: vec![lo_d.clone()],
                apps: vec![],
                shared: vec![],
                elsewhere: None,
            },
        );
        assert_eq!(app.finding_drive.len(), app.findings.len());
        assert_eq!(app.finding_drive[3], 1);
        assert_eq!(app.finding_drive_of(3), app.drive_of(&app.findings[3]));

        // Updating the same leftover path preserves alignment.
        lo_d.bytes = 600;
        let _ = app.found(
            &app_item,
            uninstall::Left {
                findings: vec![lo_d],
                apps: vec![],
                shared: vec![],
                elsewhere: None,
            },
        );
        assert_eq!(app.finding_drive.len(), app.findings.len());
        assert_eq!(app.finding_drive[3], 1);

        // Fallback works if a test mutates `findings` directly without pushing to `finding_drive`.
        let mut direct = ff(vec![PathBuf::from(r"D:\Direct\Temp")], "user-temp");
        direct.bytes = 700;
        app.checked.push(true);
        app.outcome.push(None);
        app.order[direct.group as usize].push(app.findings.len());
        app.findings.push(direct);
        assert_eq!(app.finding_drive.len() + 1, app.findings.len());
        assert_eq!(app.finding_drive_of(4), 1);
        assert_eq!(
            app.on_drive_iter(Group::CachesTemp).collect::<Vec<_>>(),
            vec![1]
        );
        app.drive_sel = 1;
        assert_eq!(
            app.on_drive_iter(Group::CachesTemp).collect::<Vec<_>>(),
            vec![0, 2, 4]
        );

        // `scan_again` clears cached drive indices.
        app.scan_again();
        assert!(app.finding_drive.is_empty());
    }

    #[test]
    fn folder_explanations_cache_reuses_and_invalidates() {
        let c_root = PathBuf::from(r"C:\");
        let dirs = KnownDirs {
            appdata: Some(c_root.join("AppData").join("Roaming")),
            local_appdata: Some(c_root.join("AppData").join("Local")),
            ..Default::default()
        };
        let (mut app, tx) = bare_app(dirs);
        tx.send(ScanEvent::Drives(vec![test_drive(&c_root)]))
            .unwrap();
        tx.send(ScanEvent::Done).unwrap();
        app.drain_events();

        let mut leaf = node("AcmeApp", 2 * GB);
        leaf.children = vec![node("Sub", GB)];
        let mut roaming = node("Roaming", 3 * GB);
        roaming.children = vec![leaf];
        let mut appdata = node("AppData", 5 * GB);
        appdata.children = vec![roaming];
        app.drives[0].tree.children = vec![appdata];
        app.drives[0].status = DriveStatus::Done(1.0);
        app.open_folder = vec!["AppData".into(), "Roaming".into(), "AcmeApp".into()];

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0))),
            ..Default::default()
        };

        // Before InstalledApps arrives, drawing populates 3 cached entries.
        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();
        let leaf_path = PathBuf::from(r"C:\")
            .join("AppData")
            .join("Roaming")
            .join("AcmeApp");
        assert_eq!(app.folder_explanations.len(), 3);
        assert_eq!(app.folder_explanations[&leaf_path].badge, "Not identified");

        // Mutating the cached entry's badge lets us prove subsequent frames reuse the cache.
        app.folder_explanations.get_mut(&leaf_path).unwrap().badge = "Cached sentinel".into();
        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();
        assert_eq!(app.folder_explanations[&leaf_path].badge, "Cached sentinel");

        // ScanEvent::InstalledApps invalidates the cache and refreshes to the installed app match.
        let acme = InstalledApp {
            name: "AcmeApp".into(),
            publisher: "Acme".into(),
            source: AppSource::Programs,
            ..Default::default()
        };
        tx.send(ScanEvent::InstalledApps(vec![acme.clone()]))
            .unwrap();
        app.drain_events();
        assert!(app.folder_explanations.is_empty());

        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();
        assert_eq!(app.folder_explanations.len(), 3);
        assert_eq!(app.folder_explanations[&leaf_path].badge, "AcmeApp data");

        // `found` invalidates the cache when an app is uninstalled.
        let _ = app.found(
            &acme,
            uninstall::Left {
                findings: vec![],
                apps: vec![],
                shared: vec![],
                elsewhere: None,
            },
        );
        assert!(app.folder_explanations.is_empty());

        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();
        assert_eq!(
            app.folder_explanations[&leaf_path].badge,
            "Possibly left behind"
        );

        // Direct `apps_loaded` mutation in tests is detected by sync_folder_explanations.
        app.apps_loaded = false;
        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();
        assert_eq!(app.folder_explanations[&leaf_path].badge, "Not identified");

        // `scan_again` clears the cache.
        app.scan_again();
        assert!(app.folder_explanations.is_empty());
        assert!(!app.folder_explanations_apps_loaded);
    }

    #[test]
    fn inspected_cache_reuses_and_invalidates() {
        let tmp =
            std::env::temp_dir().join(format!("mopper-inspected-cache-{}", std::process::id()));
        let roaming = tmp.join("AppData").join("Roaming");
        let acme_dir = roaming.join("AcmeApp");
        let sub_dir = acme_dir.join("Sub");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&sub_dir).unwrap();

        let dirs = KnownDirs {
            appdata: Some(roaming.clone()),
            local_appdata: Some(tmp.join("AppData").join("Local")),
            ..Default::default()
        };
        let (mut app, tx) = bare_app(dirs);
        tx.send(ScanEvent::Drives(vec![test_drive(&tmp)])).unwrap();
        tx.send(ScanEvent::Done).unwrap();
        app.drain_events();

        let mut root_node = node("AcmeApp", 2 * GB);
        root_node.children = vec![node("Sub", GB)];
        app.inspected = Some(InspectedFolder {
            root_path: acme_dir.clone(),
            rel_path: vec![],
            show_all: false,
            stage: InspectStage::Ready {
                root_node,
                big_files: vec![],
            },
            cache: None,
        });

        // Direct `inspected_block` call with an empty cache falls back cleanly.
        let fallback_text =
            painted(|ui| app.inspected_block(ui, &mut Clicks::default())).join("\n");
        assert!(fallback_text.contains("Not identified"));
        assert!(app.inspected.as_ref().unwrap().cache.is_none());

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0))),
            ..Default::default()
        };

        // First draw populates the cache.
        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();
        {
            let cache = app.inspected.as_ref().unwrap().cache.as_ref().unwrap();
            assert_eq!(cache.path, acme_dir);
            assert!(!cache.is_file);
            assert!(!cache.apps_loaded);
            assert_eq!(cache.explanation.badge, "Not identified");
            assert_eq!(
                cache.crumbs.last().map(|(l, _)| l.as_str()),
                Some("AcmeApp")
            );
        }

        // Mutating the cached entry proves subsequent frames reuse it.
        {
            let cache = app.inspected.as_mut().unwrap().cache.as_mut().unwrap();
            cache.explanation.badge = "Cached sentinel".into();
            cache.crumbs.last_mut().unwrap().0 = "SentinelCrumb".into();
        }
        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();
        {
            let cache = app.inspected.as_ref().unwrap().cache.as_ref().unwrap();
            assert_eq!(cache.explanation.badge, "Cached sentinel");
            assert_eq!(
                cache.crumbs.last().map(|(l, _)| l.as_str()),
                Some("SentinelCrumb")
            );
        }

        // ScanEvent::InstalledApps invalidates and refreshes to the installed app match.
        let acme = InstalledApp {
            name: "AcmeApp".into(),
            publisher: "Acme".into(),
            source: AppSource::Programs,
            ..Default::default()
        };
        tx.send(ScanEvent::InstalledApps(vec![acme.clone()]))
            .unwrap();
        app.drain_events();
        assert!(app.inspected.as_ref().unwrap().cache.is_none());

        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();
        assert_eq!(
            app.inspected
                .as_ref()
                .unwrap()
                .cache
                .as_ref()
                .unwrap()
                .explanation
                .badge,
            "AcmeApp data"
        );

        // `found` invalidates the cache when an app is uninstalled.
        let _ = app.found(
            &acme,
            uninstall::Left {
                findings: vec![],
                apps: vec![],
                shared: vec![],
                elsewhere: None,
            },
        );
        assert!(app.inspected.as_ref().unwrap().cache.is_none());

        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();
        assert_eq!(
            app.inspected
                .as_ref()
                .unwrap()
                .cache
                .as_ref()
                .unwrap()
                .explanation
                .badge,
            "Possibly left behind"
        );

        // Navigating into a child invalidates and refreshes path & breadcrumbs.
        app.apply(Clicks {
            inspect_child: Some("Sub".into()),
            ..Default::default()
        });
        assert!(app.inspected.as_ref().unwrap().cache.is_none());

        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();
        {
            let cache = app.inspected.as_ref().unwrap().cache.as_ref().unwrap();
            assert_eq!(cache.path, sub_dir);
            assert_eq!(cache.crumbs.last().map(|(l, _)| l.as_str()), Some("Sub"));
        }

        // Navigating back via breadcrumb invalidates and refreshes back to AcmeApp.
        app.navigate_breadcrumb(acme_dir.clone());
        assert!(app.inspected.as_ref().unwrap().cache.is_none());

        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();
        {
            let cache = app.inspected.as_ref().unwrap().cache.as_ref().unwrap();
            assert_eq!(cache.path, acme_dir);
            assert_eq!(
                cache.crumbs.last().map(|(l, _)| l.as_str()),
                Some("AcmeApp")
            );
        }

        // Direct `apps_loaded` mutation is detected by `sync_inspected_cache`.
        app.apps_loaded = false;
        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();
        assert_eq!(
            app.inspected
                .as_ref()
                .unwrap()
                .cache
                .as_ref()
                .unwrap()
                .explanation
                .badge,
            "Not identified"
        );

        // Direct `stage` mutation changing `is_file` is detected by `sync_inspected_cache`.
        app.inspected.as_mut().unwrap().stage = InspectStage::File { size: 1024 };
        let mut out = ctx.run_ui(input.clone(), |ui| app.draw(ui));
        out.textures_delta.clear();
        assert!(
            app.inspected
                .as_ref()
                .unwrap()
                .cache
                .as_ref()
                .unwrap()
                .is_file
        );

        // `scan_again` clears the cache.
        app.scan_again();
        assert!(app.inspected.as_ref().unwrap().cache.is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// With `show_all = true` and 1,000+ subfolders inside a bounded `ScrollArea`,
    /// `inspected_block` culls off-screen rows using `clip_rect`, keeps the exact
    /// 47 px per-row content height, delivers clicks to scrolled-to rows, and
    /// restores the 12-row view when toggling `Show fewer`.
    #[test]
    fn inspected_block_culls_offscreen_rows_and_preserves_height_click_and_toggle() {
        const TOTAL: usize = 1_000;
        const STRIDE: f32 = 47.0;
        const MB: u64 = 1024 * 1024;

        fn collect_texts_with_pos(shape: &egui::Shape, out: &mut Vec<(String, Rect)>) {
            match shape {
                egui::Shape::Text(t) => {
                    let rect = Rect::from_min_size(t.pos, t.galley.size());
                    out.push((t.galley.text().to_string(), rect));
                }
                egui::Shape::Vec(v) => {
                    for s in v {
                        collect_texts_with_pos(s, out);
                    }
                }
                _ => {}
            }
        }

        let (mut app, _tx) = bare_app(KnownDirs::default());
        let mut root_node = node("ManyFolders", 20 * GB);
        root_node.children = (0..TOTAL)
            .map(|i| node(&format!("folder_{i:04}"), (TOTAL - i) as u64 * MB))
            .collect();
        root_node.other_bytes = 80 * MB;
        app.inspected = Some(InspectedFolder {
            root_path: PathBuf::from("/c/ManyFolders"),
            rel_path: vec![],
            show_all: false,
            stage: InspectStage::Ready {
                root_node,
                big_files: vec![("big.bin".into(), 50 * MB)],
            },
            cache: None,
        });

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(720.0, 420.0));
        let base_input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };

        let render_scroll = |app: &MopperApp,
                             input: egui::RawInput,
                             scroll_y: Option<f32>|
         -> (egui::FullOutput, f32, Clicks) {
            let mut content_h = 0.0f32;
            let mut clicks = Clicks::default();
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let mut sa = egui::ScrollArea::vertical()
                        .id_salt("list")
                        .auto_shrink([false, false])
                        .max_height(380.0);
                    if let Some(y) = scroll_y {
                        sa = sa.vertical_scroll_offset(y);
                    }
                    let sr = sa.show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.set_width(ui.available_width() - 6.0);
                        app.inspected_block(ui, &mut clicks);
                    });
                    content_h = sr.content_size.y;
                });
            });
            out.textures_delta.clear();
            (out, content_h, clicks)
        };

        // 1. Collapsed (12 rows): settle layout and record baseline content height.
        let _ = render_scroll(&app, base_input.clone(), Some(0.0));
        let (_, collapsed_h, _) = render_scroll(&app, base_input.clone(), Some(0.0));

        // 2. Expand to Show all (1,000 rows).
        app.apply(Clicks {
            inspect_show_all: true,
            ..Default::default()
        });
        assert!(app.inspected.as_ref().unwrap().show_all);

        let _ = render_scroll(&app, base_input.clone(), Some(0.0));
        let (out_top, expanded_h, _) = render_scroll(&app, base_input.clone(), Some(0.0));
        let expected_h = collapsed_h + (TOTAL - INSPECT_CHILDREN_SHOWN) as f32 * STRIDE;
        assert!(
            (expanded_h - expected_h).abs() <= 0.5,
            "expected expanded height {expected_h}, got {expanded_h} (collapsed={collapsed_h})"
        );

        let mut top_texts = Vec::new();
        for c in &out_top.shapes {
            collect_texts_with_pos(&c.shape, &mut top_texts);
        }
        let top_folder_rows: Vec<&str> = top_texts
            .iter()
            .filter_map(|(t, _)| t.starts_with("folder_").then_some(t.as_str()))
            .collect();
        assert!(
            top_folder_rows.contains(&"folder_0000"),
            "expected first row at top, got {top_folder_rows:?}"
        );
        assert!(
            top_folder_rows.len() <= 20,
            "expected culled rows (<= 20) in 380 px viewport, got {}",
            top_folder_rows.len()
        );
        assert!(!top_folder_rows.contains(&"folder_0500"));

        // 3. Scroll down to row 500, verify culling and click hit-testing.
        let scroll_mid = 500.0 * STRIDE;
        let _ = render_scroll(&app, base_input.clone(), Some(scroll_mid));
        let (out_mid, mid_h, _) = render_scroll(&app, base_input.clone(), Some(scroll_mid));
        assert!((mid_h - expected_h).abs() <= 0.5);

        let mut mid_texts = Vec::new();
        for c in &out_mid.shapes {
            collect_texts_with_pos(&c.shape, &mut mid_texts);
        }
        let mid_folder_rows: Vec<&str> = mid_texts
            .iter()
            .filter_map(|(t, _)| t.starts_with("folder_").then_some(t.as_str()))
            .collect();
        assert!(
            mid_folder_rows.len() <= 20,
            "expected culled rows (<= 20) when scrolled to middle, got {}",
            mid_folder_rows.len()
        );
        assert!(!mid_folder_rows.contains(&"folder_0000"));
        assert!(!mid_folder_rows.contains(&"folder_0999"));

        let (_, target_rect) = mid_texts
            .iter()
            .find(|(t, _)| t == "folder_0500")
            .expect("folder_0500 should be visible at scroll_mid");
        let click_pos = target_rect.center();

        let mut press = base_input.clone();
        press.events = vec![
            egui::Event::PointerMoved(click_pos),
            egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let _ = render_scroll(&app, press, Some(scroll_mid));

        let mut release = base_input.clone();
        release.events = vec![
            egui::Event::PointerMoved(click_pos),
            egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let (_, _, clicks) = render_scroll(&app, release, Some(scroll_mid));
        assert_eq!(clicks.inspect_child.as_deref(), Some("folder_0500"));

        // 4. Scroll to bottom: Show fewer, big_files, and rest_other remain aligned.
        let scroll_bottom = expanded_h;
        let _ = render_scroll(&app, base_input.clone(), Some(scroll_bottom));
        let (out_bot, bot_h, _) = render_scroll(&app, base_input.clone(), Some(scroll_bottom));
        assert!((bot_h - expected_h).abs() <= 0.5);
        let mut bot_texts = Vec::new();
        for c in &out_bot.shapes {
            collect_texts_with_pos(&c.shape, &mut bot_texts);
        }
        assert!(bot_texts.iter().any(|(t, _)| t == "Show fewer"));
        assert!(bot_texts.iter().any(|(t, _)| t == "big.bin"));
        assert!(bot_texts
            .iter()
            .any(|(t, _)| t == "Files and small folders"));

        // 5. Toggle Show fewer restores INSPECT_CHILDREN_SHOWN (12) rows and height.
        app.apply(Clicks {
            inspect_show_all: true,
            ..Default::default()
        });
        assert!(!app.inspected.as_ref().unwrap().show_all);
        let _ = render_scroll(&app, base_input.clone(), Some(0.0));
        let (_, restored_h, _) = render_scroll(&app, base_input, Some(0.0));
        assert!(
            (restored_h - collapsed_h).abs() <= 0.5,
            "expected restored height {collapsed_h}, got {restored_h}"
        );
    }

    /// Edge cases for `inspected_block` row culling: empty child list, clip rect
    /// completely above or below the list, and inverted/empty clip rect.
    #[test]
    fn inspected_block_culling_handles_empty_scrolled_past_and_inverted_clip_rects() {
        const MB: u64 = 1024 * 1024;
        let (mut app, _tx) = bare_app(KnownDirs::default());
        let mut root_node = node("EdgeFolder", 10 * GB);
        root_node.children = (0..50).map(|i| node(&format!("sub_{i:02}"), MB)).collect();
        root_node.other_bytes = 2 * MB;
        app.inspected = Some(InspectedFolder {
            root_path: PathBuf::from("/c/EdgeFolder"),
            rel_path: vec![],
            show_all: true,
            stage: InspectStage::Ready {
                root_node,
                big_files: vec![],
            },
            cache: None,
        });

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(720.0, 420.0))),
            ..Default::default()
        };

        // Inverted / empty clip rect (Rect::NOTHING) must not panic.
        let mut out = ctx.run_ui(input.clone(), |ui| {
            ui.set_clip_rect(Rect::NOTHING);
            app.inspected_block(ui, &mut Clicks::default());
        });
        out.textures_delta.clear();

        // Clip rect completely above list (list starts far below clip.max.y).
        let mut out = ctx.run_ui(input.clone(), |ui| {
            ui.add_space(600.0);
            ui.set_clip_rect(Rect::from_min_max(
                Pos2::new(0.0, 0.0),
                Pos2::new(720.0, 200.0),
            ));
            app.inspected_block(ui, &mut Clicks::default());
        });
        out.textures_delta.clear();

        // Clip rect completely below list (scrolled past all 50 rows).
        let mut out = ctx.run_ui(input.clone(), |ui| {
            ui.set_clip_rect(Rect::from_min_max(
                Pos2::new(0.0, 10_000.0),
                Pos2::new(720.0, 10_400.0),
            ));
            app.inspected_block(ui, &mut Clicks::default());
        });
        out.textures_delta.clear();

        // Empty child list (`shown == 0`) with `other_bytes > 0`.
        if let Some(insp) = &mut app.inspected {
            if let InspectStage::Ready { root_node, .. } = &mut insp.stage {
                root_node.children.clear();
            }
        }
        let mut out = ctx.run_ui(input, |ui| {
            app.inspected_block(ui, &mut Clicks::default());
        });
        out.textures_delta.clear();
    }

    /// Tabbing through virtualized directory rows in `inspected_block` enters the
    /// 1-row overscan buffer and scrolls the outer `ScrollArea` smoothly.
    #[test]
    fn inspected_block_tab_focus_scrolls_into_overscan_rows() {
        const MB: u64 = 1024 * 1024;
        let (mut app, _tx) = bare_app(KnownDirs::default());
        let mut root_node = node("TabFolder", 10 * GB);
        root_node.children = (0..100)
            .map(|i| node(&format!("tabdir_{i:03}"), MB))
            .collect();
        app.inspected = Some(InspectedFolder {
            root_path: PathBuf::from("/c/TabFolder"),
            rel_path: vec![],
            show_all: true,
            stage: InspectStage::Ready {
                root_node,
                big_files: vec![],
            },
            cache: None,
        });

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let size = Vec2::new(720.0, 320.0);
        let run = |input: egui::RawInput| -> f32 {
            let mut offset = 0.0f32;
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let sr = egui::ScrollArea::vertical()
                        .id_salt("list")
                        .auto_shrink([false, false])
                        .max_height(280.0)
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.set_width(ui.available_width() - 6.0);
                            app.inspected_block(ui, &mut Clicks::default());
                        });
                    offset = sr.state.clamped_offset().y;
                });
            });
            out.textures_delta.clear();
            offset
        };

        let mut last_offset = run(idle_input(size));
        assert_eq!(last_offset, 0.0);

        let mut t = 0.0f64;
        for _ in 0..16 {
            t += 0.25;
            let mut tab = tab_input(size);
            tab.time = Some(t);
            let _ = run(tab);
            t += 0.25;
            let mut idle = idle_input(size);
            idle.time = Some(t);
            last_offset = run(idle);
        }
        assert!(
            last_offset > 100.0,
            "expected Tab navigation through virtualized rows to scroll ScrollArea, offset={last_offset}"
        );
    }

    /// Relative luminance of an opaque sRGB channel value (0..=255) per WCAG 2.1.
    fn srgb_channel_luminance(c: f64) -> f64 {
        let s = c / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }

    /// Relative luminance of an opaque `(r, g, b)` color per WCAG 2.1.
    fn relative_luminance(r: f64, g: f64, b: f64) -> f64 {
        0.2126 * srgb_channel_luminance(r)
            + 0.7152 * srgb_channel_luminance(g)
            + 0.0722 * srgb_channel_luminance(b)
    }

    /// WCAG 2.1 contrast ratio of `fg` (premultiplied alpha) composited over
    /// opaque `bg`.
    fn contrast_ratio(fg: Color32, bg: Color32) -> f64 {
        let a = fg.a() as f64 / 255.0;
        let r = (fg.r() as f64 + bg.r() as f64 * (1.0 - a)).clamp(0.0, 255.0);
        let g = (fg.g() as f64 + bg.g() as f64 * (1.0 - a)).clamp(0.0, 255.0);
        let b = (fg.b() as f64 + bg.b() as f64 * (1.0 - a)).clamp(0.0, 255.0);
        let l1 = relative_luminance(r, g, b);
        let l2 = relative_luminance(bg.r() as f64, bg.g() as f64, bg.b() as f64);
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// Collect all shapes emitted while drawing `draw`.
    fn painted_shapes(draw: impl FnMut(&mut Ui)) -> Vec<egui::Shape> {
        fn flatten(s: &egui::Shape, out: &mut Vec<egui::Shape>) {
            match s {
                egui::Shape::Vec(v) => v.iter().for_each(|c| flatten(c, out)),
                other => out.push(other.clone()),
            }
        }
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, draw);
        out.textures_delta.clear();
        let mut shapes = Vec::new();
        out.shapes
            .iter()
            .for_each(|c| flatten(&c.shape, &mut shapes));
        shapes
    }

    /// Active non-text UI components (header pill border, drive chip borders,
    /// submerged tank ticks, and scrollbar thumbs) must meet WCAG 2.1 AA 1.4.11
    /// (>= 3.0:1 contrast).
    #[test]
    fn active_non_text_contrast_meets_wcag_aa() {
        let pairings = [
            (
                "header pill / unselected chip OUTLINE on ABYSS",
                OUTLINE,
                ABYSS,
            ),
            ("selected chip SHALLOWS on ABYSS", SHALLOWS, ABYSS),
            ("selected chip SHALLOWS on CURRENT", SHALLOWS, CURRENT),
            (
                "submerged tank tick FOAM*0.75 on WATER",
                FOAM.gamma_multiply(0.75),
                WATER,
            ),
            (
                "above-water tank tick FOAM*0.75 on DEEP",
                FOAM.gamma_multiply(0.75),
                DEEP,
            ),
            (
                "tank outline / unchecked box OUTLINE on DEEP",
                OUTLINE,
                DEEP,
            ),
            (
                "retry progress track RETRY_TRACK_STROKE on ABYSS",
                RETRY_TRACK_STROKE,
                ABYSS,
            ),
            (
                "retry progress track RETRY_TRACK_STROKE on DEEP",
                RETRY_TRACK_STROKE,
                DEEP,
            ),
            ("retry progress fill SHALLOWS on DEEP", SHALLOWS, DEEP),
        ];
        for (name, fg, bg) in pairings {
            let ratio = contrast_ratio(fg, bg);
            assert!(ratio >= 3.0, "{name} contrast {ratio:.2}:1 is below 3.0:1");
        }
        // Selected chip text must also meet WCAG AA normal text contrast (>= 4.5:1).
        let chip_text = contrast_ratio(FOAM, CURRENT);
        assert!(
            chip_text >= 4.5,
            "selected chip FOAM on CURRENT contrast {chip_text:.2}:1 is below 4.5:1"
        );

        // Verify setup_style() scrollbar fills meet >= 3.0:1 on both ABYSS and DEEP
        // and keep hover/active states visually distinct from inactive.
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let style = ctx.global_style();
        let inactive = style.visuals.widgets.inactive.bg_fill;
        let hovered = style.visuals.widgets.hovered.bg_fill;
        let active = style.visuals.widgets.active.bg_fill;
        assert_eq!(inactive, OUTLINE);
        assert_eq!(hovered, MIST);
        assert_eq!(active, MIST);
        assert_ne!(inactive, hovered);
        assert_ne!(inactive, active);
        for (label, fill) in [
            ("inactive", inactive),
            ("hovered", hovered),
            ("active", active),
        ] {
            for (bg_name, bg) in [("ABYSS", ABYSS), ("DEEP", DEEP)] {
                let ratio = contrast_ratio(fill, bg);
                assert!(
                    ratio >= 3.0,
                    "scrollbar {label} on {bg_name} contrast {ratio:.2}:1 is below 3.0:1"
                );
            }
        }
    }

    /// Selectable folder path text in `path_copy_row` must meet WCAG 2.2 AA
    /// 1.4.3 (>= 4.5:1) against both its resting `ABYSS` frame and the global
    /// `visuals.selection.bg_fill` (`WATER`) when selected.
    #[test]
    fn selectable_path_text_contrast_meets_wcag_aa() {
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let selection_bg = ctx.global_style().visuals.selection.bg_fill;

        let resting_ratio = contrast_ratio(FOAM, ABYSS);
        assert!(
            resting_ratio >= 4.5,
            "FOAM on ABYSS contrast {resting_ratio:.2}:1 is below 4.5:1"
        );
        let selected_ratio = contrast_ratio(FOAM, selection_bg);
        assert!(
            selected_ratio >= 4.5,
            "FOAM on selection.bg_fill contrast {selected_ratio:.2}:1 is below 4.5:1"
        );

        let sample_path = r"C:\Users\alice\AppData\Local\Example\Cache";
        let shapes = painted_shapes(|ui| {
            path_copy_row(ui, sample_path, false);
        });
        let path_colors: Vec<Color32> = shapes
            .iter()
            .filter_map(|s| match s {
                egui::Shape::Text(t) if t.galley.text() == sample_path => Some(
                    t.galley
                        .job
                        .sections
                        .iter()
                        .map(|sec| {
                            t.override_text_color.unwrap_or_else(|| {
                                if sec.format.color == Color32::PLACEHOLDER {
                                    t.fallback_color
                                } else {
                                    sec.format.color
                                }
                            })
                        })
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .flatten()
            .collect();
        assert!(
            !path_colors.is_empty(),
            "path_copy_row should paint the selectable path text"
        );
        for color in path_colors {
            assert_eq!(color, FOAM, "path_copy_row path text should use FOAM");
            let ratio = contrast_ratio(color, selection_bg);
            assert!(
                ratio >= 4.5,
                "path_copy_row text on selection.bg_fill contrast {ratio:.2}:1 is below 4.5:1"
            );
        }
    }

    /// Painted shapes for header pill, drive chips, and tank ticks use the
    /// high-contrast Water palette tokens rather than decorative SHORE or
    /// low-alpha ticks.
    #[test]
    fn painted_controls_use_high_contrast_tokens() {
        let (app, _tx) = bare_app(KnownDirs::default());
        let header_shapes = painted_shapes(|ui| app.header(ui, &mut Clicks::default()));
        let pill_strokes: Vec<Color32> = header_shapes
            .iter()
            .filter_map(|s| match s {
                egui::Shape::Rect(r) if r.stroke.width == 1.0 && r.corner_radius.nw == 11 => {
                    Some(r.stroke.color)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            pill_strokes,
            vec![OUTLINE],
            "header pill should stroke with OUTLINE"
        );

        let selected_chip = painted_shapes(|ui| {
            chip(ui, "C: 142 GB free", true);
        });
        assert!(
            selected_chip
                .iter()
                .any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == CURRENT)),
            "selected chip should fill with CURRENT"
        );
        let selected_stroke = selected_chip
            .iter()
            .find_map(|s| match s {
                egui::Shape::Rect(r) if r.stroke.width > 0.0 => Some(r.stroke),
                _ => None,
            })
            .expect("selected chip should paint a border stroke");
        assert_eq!(
            selected_stroke.color, SHALLOWS,
            "selected chip should stroke with SHALLOWS"
        );
        assert_eq!(
            selected_stroke.width, 1.5,
            "selected chip should use a 1.5 px border stroke"
        );
        assert!(
            contrast_ratio(selected_stroke.color, ABYSS) >= 3.0,
            "selected chip border must meet 3.0:1 contrast on ABYSS"
        );

        let unselected_chip = painted_shapes(|ui| {
            chip(ui, "D: 410 GB", false);
        });
        assert!(
            !unselected_chip
                .iter()
                .any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == CURRENT)),
            "unselected chip should not fill with CURRENT"
        );
        let unselected_stroke = unselected_chip
            .iter()
            .find_map(|s| match s {
                egui::Shape::Rect(r) if r.stroke.width > 0.0 => Some(r.stroke),
                _ => None,
            })
            .expect("unselected chip should paint a border stroke");
        assert_eq!(
            unselected_stroke.color, OUTLINE,
            "unselected chip should stroke with OUTLINE"
        );
        assert_eq!(
            unselected_stroke.width, 1.0,
            "unselected chip should use a 1.0 px border stroke"
        );
        assert!(
            contrast_ratio(unselected_stroke.color, ABYSS) >= 3.0,
            "unselected chip border must meet 3.0:1 contrast on ABYSS"
        );
        assert_ne!(
            selected_stroke.color, unselected_stroke.color,
            "selected and unselected chip border colors must be distinct"
        );
        assert!(
            selected_stroke.width > unselected_stroke.width,
            "selected chip border must be thicker than unselected chip border"
        );

        let d = DriveState {
            info: test_drive(std::path::Path::new(r"C:\")),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(0.0),
            denied: vec![],
        };
        let tank_shapes = painted_shapes(|ui| {
            app.tank(ui, &d, 0, Vec2::new(88.0, 320.0));
        });
        let tick_colors: Vec<Color32> = tank_shapes
            .iter()
            .filter_map(|s| match s {
                egui::Shape::LineSegment { points, stroke }
                    if (points[1].x - points[0].x - 8.0).abs() < 0.01 =>
                {
                    Some(stroke.color)
                }
                _ => None,
            })
            .collect();
        assert_eq!(tick_colors.len(), 4, "tank should draw 4 interval ticks");
        for color in tick_colors {
            assert_eq!(color, FOAM.gamma_multiply(0.75));
            assert!(contrast_ratio(color, WATER) >= 3.0);
        }

        // Retry progress bar track must stroke with RETRY_TRACK_STROKE (OUTLINE)
        // at 0% progress (no SHALLOWS fill) and partial progress (with SHALLOWS fill).
        let (mut retry_app, _rtx) = bare_app(KnownDirs::default());
        let (_jtx, jrx) = std::sync::mpsc::channel();
        let make_job = |name: &str| RetryJob {
            job: elevated::Job {
                path: PathBuf::from(name),
                older_than: 0,
            },
            targets: Vec::new(),
        };
        retry_app.retry = Some(RetryState {
            handle: Some(std::thread::spawn(|| Ok(0))),
            jobs: vec![make_job("A"), make_job("B")],
            rx: jrx,
            results: vec![None; 2],
            done: 0,
            cancel: elevated::RetryCancel::new(),
            cancelling: false,
        });
        let retry_zero = painted_shapes(|ui| retry_app.retry_block(ui, &mut Clicks::default()));
        let track_strokes: Vec<Stroke> = retry_zero
            .iter()
            .filter_map(|s| match s {
                egui::Shape::Rect(r) if r.stroke.width > 0.0 && r.corner_radius.nw == 3 => {
                    Some(r.stroke)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            track_strokes,
            vec![Stroke::new(1.0, RETRY_TRACK_STROKE)],
            "retry progress bar track should stroke with 1.0 px RETRY_TRACK_STROKE"
        );
        assert!(
            retry_zero.iter().any(
                |s| matches!(s, egui::Shape::Rect(r) if r.fill == DEEP && r.corner_radius.nw == 3)
            ),
            "retry progress bar track should fill with DEEP"
        );
        assert!(
            !retry_zero
                .iter()
                .any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == SHALLOWS)),
            "retry progress bar at 0% should not paint a SHALLOWS fill"
        );

        retry_app.retry.as_mut().unwrap().done = 1;
        let retry_half = painted_shapes(|ui| retry_app.retry_block(ui, &mut Clicks::default()));
        assert!(
            retry_half
                .iter()
                .any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == SHALLOWS && r.corner_radius.nw == 3)),
            "retry progress bar at 50% should paint a SHALLOWS active fill"
        );
    }

    fn step(ctx: &egui::Context, input: egui::RawInput, app: &mut MopperApp) -> egui::FullOutput {
        let mut out = ctx.run_ui(input, |ui| app.draw(ui));
        out.textures_delta.clear();
        out
    }

    fn key_input(key: egui::Key, modifiers: egui::Modifiers) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0))),
            focused: true,
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }],
            ..Default::default()
        }
    }

    fn frame_input() -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0))),
            focused: true,
            ..Default::default()
        }
    }

    fn flatten_shapes(out: &egui::FullOutput) -> Vec<egui::Shape> {
        fn go(s: &egui::Shape, acc: &mut Vec<egui::Shape>) {
            match s {
                egui::Shape::Vec(v) => v.iter().for_each(|c| go(c, acc)),
                other => acc.push(other.clone()),
            }
        }
        let mut shapes = Vec::new();
        out.shapes.iter().for_each(|c| go(&c.shape, &mut shapes));
        shapes
    }

    fn shape_texts(shapes: &[egui::Shape]) -> Vec<String> {
        shapes
            .iter()
            .filter_map(|s| match s {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect()
    }

    fn shapes_contain_text(shapes: &[egui::Shape], needle: &str) -> bool {
        shapes.iter().any(|s| match s {
            egui::Shape::Text(t) => t.galley.text().contains(needle),
            _ => false,
        })
    }

    fn shapes_have_focus_ring(shapes: &[egui::Shape]) -> bool {
        shapes.iter().any(|s| match s {
            egui::Shape::Rect(r) => {
                r.stroke.color == SHALLOWS && (r.stroke.width - 2.0).abs() < 0.01
            }
            _ => false,
        })
    }

    fn tooltip_key_event(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn tooltip_raw_input(events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            events,
            ..Default::default()
        }
    }

    fn run_ui_settled(
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        mut f: impl FnMut(&mut Ui),
    ) -> Vec<egui::Shape> {
        let mut draw = |ui: &mut Ui| {
            update_keyboard_focus_mode(ui.ctx());
            f(ui);
        };
        let mut out = ctx.run_ui(tooltip_raw_input(events), &mut draw);
        out.textures_delta.clear();
        for _ in 0..3 {
            if !out
                .viewport_output
                .values()
                .any(|v| v.repaint_delay.is_zero())
            {
                break;
            }
            out = ctx.run_ui(tooltip_raw_input(vec![]), &mut draw);
            out.textures_delta.clear();
        }
        flatten_shapes(&out)
    }

    /// Keyboard focus opens accessible tooltips, Escape dismisses while keeping
    /// focus on the trigger and consuming Escape, and focus cycling re-arms it.
    #[test]
    fn accessible_tooltip_focus_open_and_escape_dismiss() {
        let ctx = egui::Context::default();
        setup_style(&ctx);

        let tip_text = "Detailed safety explanation for keyboard users";

        let run = |events: Vec<egui::Event>| -> (Vec<egui::Shape>, egui::Id, bool) {
            let mut first_id = egui::Id::NULL;
            let mut escape_leaked = false;
            let shapes = run_ui_settled(&ctx, events, |ui| {
                let (r1, resp1) = ui
                    .allocate_exact_size(Vec2::new(160.0, 28.0), Sense::focusable_noninteractive());
                first_id = resp1.id;
                paint_focus_ring(ui, r1, 6.0, &resp1);
                accessible_tooltip(&resp1, tip_text);

                let (_r2, resp2) = ui
                    .allocate_exact_size(Vec2::new(160.0, 28.0), Sense::focusable_noninteractive());
                accessible_tooltip(&resp2, "Second tooltip");

                // Simulate an unrelated confirmation handler checking Escape after widgets.
                escape_leaked |= ui.input(|i| i.key_pressed(egui::Key::Escape));
            });
            (shapes, first_id, escape_leaked)
        };

        // Frame 1: unfocused, tooltip closed.
        let (shapes, first_id, _) = run(vec![]);
        assert!(!shapes_contain_text(&shapes, tip_text));
        assert!(!shapes_have_focus_ring(&shapes));

        // Frame 2: Tab focuses first trigger -> focus ring + tooltip open.
        let (shapes, _, _) = run(vec![tooltip_key_event(
            egui::Key::Tab,
            egui::Modifiers::NONE,
        )]);
        assert!(ctx.memory(|m| m.has_focus(first_id)));
        assert!(shapes_have_focus_ring(&shapes));
        assert!(
            shapes_contain_text(&shapes, tip_text),
            "expected tooltip text, got texts={:?}",
            shape_texts(&shapes),
        );

        // Frame 3: Escape dismisses tooltip, keeps focus on trigger, and consumes Escape.
        let (shapes, _, escape_leaked) = run(vec![tooltip_key_event(
            egui::Key::Escape,
            egui::Modifiers::NONE,
        )]);
        assert!(
            !shapes_contain_text(&shapes, tip_text),
            "Escape should dismiss tooltip"
        );
        assert!(
            ctx.memory(|m| m.has_focus(first_id)),
            "Escape must keep focus on trigger"
        );
        assert!(
            !escape_leaked,
            "Escape must be consumed by tooltip dismissal"
        );

        // Frame 4: Still focused -> stays dismissed.
        let (shapes, _, _) = run(vec![]);
        assert!(ctx.memory(|m| m.has_focus(first_id)));
        assert!(!shapes_contain_text(&shapes, tip_text));

        // Frame 5: Tab moves focus to second widget -> clears dismissal on first.
        let (shapes, _, _) = run(vec![tooltip_key_event(
            egui::Key::Tab,
            egui::Modifiers::NONE,
        )]);
        assert!(!ctx.memory(|m| m.has_focus(first_id)));
        assert!(shapes_contain_text(&shapes, "Second tooltip"));

        // Frame 6: Shift+Tab returns focus to first widget -> tooltip opens again.
        let (shapes, _, _) = run(vec![tooltip_key_event(
            egui::Key::Tab,
            egui::Modifiers::SHIFT,
        )]);
        assert!(ctx.memory(|m| m.has_focus(first_id)));
        assert!(shapes_contain_text(&shapes, tip_text));
    }

    /// Hovering a trigger opens the tooltip; moving the pointer across the gap
    /// onto the tooltip popup rectangle keeps it open (WCAG 1.4.13 / F95);
    /// leaving both rectangles closes it.
    #[test]
    fn accessible_tooltip_hover_bridge_persists_on_popup() {
        let ctx = egui::Context::default();
        setup_style(&ctx);

        let tip_text = "Hoverable persistent tooltip body";

        let run = |pos: Pos2, extra: Vec<egui::Event>| -> (Vec<egui::Shape>, Rect, egui::Id) {
            let mut events = vec![egui::Event::PointerMoved(pos)];
            events.extend(extra);
            let mut trigger_rect = Rect::NOTHING;
            let mut trigger_id = egui::Id::NULL;
            let shapes = run_ui_settled(&ctx, events, |ui| {
                let (rect, resp) = ui
                    .allocate_exact_size(Vec2::new(160.0, 28.0), Sense::focusable_noninteractive());
                trigger_rect = rect;
                trigger_id = resp.id;
                accessible_tooltip(&resp, tip_text);
            });
            (shapes, trigger_rect, trigger_id)
        };

        // Prime layout.
        let (_, trigger_rect, trigger_id) = run(Pos2::new(800.0, 600.0), vec![]);

        // Hover trigger -> tooltip opens and records its popup rect.
        let (shapes, _, _) = run(trigger_rect.center(), vec![]);
        assert!(
            shapes_contain_text(&shapes, tip_text),
            "got texts={:?}",
            shape_texts(&shapes)
        );
        let tooltip_rect = ctx
            .data(|d| d.get_temp::<Rect>(trigger_id.with("accessible_tooltip_rect")))
            .expect("open tooltip should store its popup rect");

        // Move pointer into the gap between trigger and tooltip -> stays open.
        let gap_point = Pos2::new(
            trigger_rect
                .center()
                .x
                .clamp(tooltip_rect.min.x, tooltip_rect.max.x),
            (trigger_rect.max.y + tooltip_rect.min.y) * 0.5,
        );
        let (shapes, _, _) = run(gap_point, vec![]);
        assert!(
            shapes_contain_text(&shapes, tip_text),
            "tooltip must stay open across the gap"
        );

        // Move pointer onto the tooltip surface itself -> stays open.
        let (shapes, _, _) = run(tooltip_rect.center(), vec![]);
        assert!(
            shapes_contain_text(&shapes, tip_text),
            "tooltip must stay open while hovering popup"
        );

        // Move pointer away from both -> closes.
        let (shapes, _, _) = run(Pos2::new(900.0, 700.0), vec![]);
        assert!(
            !shapes_contain_text(&shapes, tip_text),
            "tooltip should close after leaving both rects"
        );
    }

    /// Collect all painted text strings with their screen rects at `viewport`.
    fn painted_text_rects(viewport: Vec2, mut draw: impl FnMut(&mut Ui)) -> Vec<(String, Rect)> {
        fn collect(s: &egui::Shape, out: &mut Vec<(String, Rect)>) {
            match s {
                egui::Shape::Text(t) => out.push((
                    t.galley.text().to_string(),
                    t.galley.rect.translate(t.pos.to_vec2()),
                )),
                egui::Shape::Vec(v) => v.iter().for_each(|c| collect(c, out)),
                _ => {}
            }
        }
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, viewport)),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, &mut draw);
        out.textures_delta.clear();
        let mut texts = Vec::new();
        out.shapes
            .iter()
            .for_each(|c| collect(&c.shape, &mut texts));
        texts
    }

    /// Clicks the rendered text equal to `target` inside `draw` and returns the
    /// resulting `Clicks`.
    fn click_text_in(
        viewport: Vec2,
        target: &str,
        mut draw: impl FnMut(&mut Ui, &mut Clicks),
    ) -> Clicks {
        fn find_rect(s: &egui::Shape, target: &str) -> Option<Rect> {
            match s {
                egui::Shape::Text(t) if t.galley.text() == target => {
                    Some(t.galley.rect.translate(t.pos.to_vec2()))
                }
                egui::Shape::Vec(v) => v.iter().find_map(|c| find_rect(c, target)),
                _ => None,
            }
        }
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let screen = Some(Rect::from_min_size(Pos2::ZERO, viewport));
        let mut rect = None;
        for _ in 0..2 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: screen,
                    ..Default::default()
                },
                |ui| {
                    draw(ui, &mut Clicks::default());
                },
            );
            out.textures_delta.clear();
            rect = out.shapes.iter().find_map(|c| find_rect(&c.shape, target));
        }
        let rect = rect.unwrap_or_else(|| panic!("target text {target:?} not painted"));
        let pos = rect.center();
        let mut clicks = Clicks::default();
        let input = egui::RawInput {
            screen_rect: screen,
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            draw(ui, &mut clicks);
        });
        out.textures_delta.clear();
        clicks
    }

    #[test]
    fn recovery_action_maps_to_clicks_fields() {
        assert_eq!(
            RecoveryAction::Tool(WinTool::RecycleBin).label(),
            "Open Recycle Bin"
        );
        assert_eq!(
            RecoveryAction::Tool(WinTool::InstalledApps).label(),
            "Open Installed apps"
        );
        assert_eq!(RecoveryAction::RetryAdmin.label(), "Retry as administrator");
        assert_eq!(RecoveryAction::ScanAgain.label(), "Scan again");
        assert_eq!(RecoveryAction::OpenFinding(3).label(), "Open details");

        let mut c = Clicks::default();
        RecoveryAction::Tool(WinTool::RecycleBin).trigger(&mut c);
        assert_eq!(c.tool, Some(WinTool::RecycleBin));

        let mut c = Clicks::default();
        RecoveryAction::RetryAdmin.trigger(&mut c);
        assert!(c.retry);

        let mut c = Clicks::default();
        RecoveryAction::ScanAgain.trigger(&mut c);
        assert!(c.scan_again);

        let mut c = Clicks::default();
        RecoveryAction::OpenFinding(3).trigger(&mut c);
        assert_eq!(c.toggle_open, Some(3));
        assert!(c.scroll_to_open);
    }

    #[test]
    fn what_happened_renders_and_triggers_recovery_links_with_busy_guard() {
        let mut r = Receipt {
            measured: 500,
            ..Default::default()
        };
        r.recycled.count = 3;
        r.recycled.files = 3;
        r.recycled.bytes = 400;
        r.in_use.count = 1;
        r.in_use.bytes = 100;
        let outcome: Result<Receipt, CleanError> = Ok(r);
        let vp = Vec2::new(400.0, 600.0);

        let texts = painted(|ui| {
            ui.set_width(200.0);
            what_happened(ui, 0, &outcome, "C:", true, true, &mut Clicks::default());
        });
        assert!(texts.iter().any(|t| t == "Open Recycle Bin"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "Scan again"), "{texts:?}");

        let c_bin = click_text_in(vp, "Open Recycle Bin", |ui, c| {
            ui.set_width(200.0);
            what_happened(ui, 0, &outcome, "C:", true, true, c);
        });
        assert_eq!(c_bin.tool, Some(WinTool::RecycleBin));

        let c_scan = click_text_in(vp, "Scan again", |ui, c| {
            ui.set_width(200.0);
            what_happened(ui, 0, &outcome, "C:", true, true, c);
        });
        assert!(c_scan.scan_again);

        // Busy-state guard: Scan again is omitted when can_scan_again is false.
        let busy_texts = painted(|ui| {
            ui.set_width(200.0);
            what_happened(ui, 0, &outcome, "C:", false, false, &mut Clicks::default());
        });
        assert!(
            busy_texts.iter().any(|t| t == "Open Recycle Bin"),
            "{busy_texts:?}"
        );
        assert!(
            !busy_texts.iter().any(|t| t == "Scan again"),
            "must omit Scan again when busy: {busy_texts:?}"
        );

        // Changed files also offer Scan again when idle.
        let mut changed_r = Receipt {
            measured: 200,
            ..Default::default()
        };
        changed_r.changed.count = 1;
        changed_r.changed.bytes = 200;
        let changed_outcome: Result<Receipt, CleanError> = Ok(changed_r);
        let c_changed = click_text_in(vp, "Scan again", |ui, c| {
            ui.set_width(200.0);
            what_happened(ui, 0, &changed_outcome, "C:", true, true, c);
        });
        assert!(c_changed.scan_again);
    }

    #[test]
    fn receipt_renders_inline_retry_as_administrator_link_with_busy_guard() {
        let mut f = crate::clean::tests::finding_for(
            vec![PathBuf::from(r"C:\Windows\Temp")],
            "windows-temp",
        );
        f.bytes = 1024;
        f.unreadable = 2;
        let vp = Vec2::new(400.0, 400.0);

        let texts = painted(|ui| {
            ui.set_width(200.0);
            receipt(ui, &f, 1024, 0, true, &mut Clicks::default());
        });
        assert!(
            texts.iter().any(|t| t == "Retry as administrator"),
            "{texts:?}"
        );
        assert!(
            !texts
                .iter()
                .any(|t| t.contains("under the largest folders")),
            "old prose redirect should be replaced: {texts:?}"
        );

        let c = click_text_in(vp, "Retry as administrator", |ui, c| {
            ui.set_width(200.0);
            receipt(ui, &f, 1024, 0, true, c);
        });
        assert!(c.retry);

        // Busy-state guard: omitted when retry is false.
        let busy = painted(|ui| {
            ui.set_width(200.0);
            receipt(ui, &f, 1024, 0, false, &mut Clicks::default());
        });
        assert!(
            !busy.iter().any(|t| t == "Retry as administrator"),
            "{busy:?}"
        );
    }

    #[test]
    fn dock_renders_inline_recovery_links_and_respects_layout_budget() {
        let (mut app, _events) = bare_app(KnownDirs::default());
        let root = PathBuf::from(r"C:\");
        app.drives.push(DriveState {
            info: test_drive(&root),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(0.0),
            denied: vec![],
        });
        app.auto_done = true;
        app.scans_running = 0;
        let f = crate::clean::tests::finding_for(vec![root.join("Temp")], "thumbnails");
        app.order[f.group as usize].push(0);
        app.checked.push(false);
        app.outcome
            .push(Some(Err(CleanError::Refused(clean::Refused::AppRunning {
                app: "Example".into(),
                exe: "example.exe".into(),
            }))));
        app.findings.push(f);
        app.last_clean = Some(Cleaned {
            drive: 0,
            deleted: 0,
            recycled: 1_240_000_000,
            left: 0,
            problems: 0,
            refused: 1,
            first_issue: Some(0),
            stopped: false,
        });

        // At 1180x760 both Open details and Open Recycle Bin render without overlapping Scan again.
        let wide = Vec2::new(1180.0, 68.0);
        let wide_items = painted_text_rects(wide, |ui| app.dock(ui, &mut Clicks::default()));
        let scan_rect = wide_items
            .iter()
            .find(|(t, _)| t == "Scan again")
            .expect("Scan again button")
            .1;
        let details_rect = wide_items
            .iter()
            .find(|(t, _)| t == "Open details")
            .expect("Open details link")
            .1;
        let bin_rect = wide_items
            .iter()
            .find(|(t, _)| t == "Open Recycle Bin")
            .expect("Open Recycle Bin link")
            .1;
        assert!(
            details_rect.max.x < bin_rect.min.x,
            "Open details should sit left of Open Recycle Bin"
        );
        assert!(
            bin_rect.max.x < scan_rect.min.x - 16.0,
            "links must not overlap Scan again button"
        );

        let c_bin = click_text_in(wide, "Open Recycle Bin", |ui, c| app.dock(ui, c));
        assert_eq!(c_bin.tool, Some(WinTool::RecycleBin));
        let c_details = click_text_in(wide, "Open details", |ui, c| app.dock(ui, c));
        assert_eq!(c_details.toggle_open, Some(0));
        assert!(c_details.scroll_to_open);

        // At narrow width, secondary actions drop whole when they don't fit beside the buttons.
        let narrow = Vec2::new(500.0, 68.0);
        let narrow_items = painted_text_rects(narrow, |ui| app.dock(ui, &mut Clicks::default()));
        let narrow_scan = narrow_items
            .iter()
            .find(|(t, _)| t == "Scan again")
            .expect("Scan again button")
            .1;
        // The compact dock uses "Recycled" when the full sentence won't fit.
        let bytes = amount(1_240_000_000);
        let primary = narrow_items
            .iter()
            .find(|(t, _)| {
                t == &format!("Moved {bytes} to the Recycle Bin")
                    || t == &format!("Recycled {bytes} on C:")
                    || t == &format!("Recycled {bytes}")
            })
            .unwrap_or_else(|| panic!("missing recycled amount: {narrow_items:?}"));
        assert!(
            primary.1.min.x >= 0.0 && primary.1.max.x <= narrow_scan.min.x - 16.0,
            "{narrow_items:?}"
        );
        for (t, r) in &narrow_items {
            if t == "Open details" || t == "Open Recycle Bin" {
                assert!(
                    r.max.x < narrow_scan.min.x - 16.0,
                    "narrow link {t:?} overlapped button: {r:?} vs {narrow_scan:?}"
                );
            }
        }
    }

    /// Collect all 2 px SHALLOWS outside focus rings as `(clip_rect, rect, corner_radius)`.
    fn focus_rings(out: &egui::FullOutput) -> Vec<(Rect, Rect, CornerRadius)> {
        fn collect(clip: Rect, s: &egui::Shape, out: &mut Vec<(Rect, Rect, CornerRadius)>) {
            match s {
                egui::Shape::Rect(r)
                    if r.stroke.color == SHALLOWS
                        && (r.stroke.width - 2.0).abs() < 0.01
                        && r.stroke_kind == egui::StrokeKind::Outside =>
                {
                    out.push((clip, r.rect, r.corner_radius));
                }
                egui::Shape::Vec(v) => v.iter().for_each(|c| collect(clip, c, out)),
                _ => {}
            }
        }
        let mut rings = Vec::new();
        for c in &out.shapes {
            collect(c.clip_rect, &c.shape, &mut rings);
        }
        rings
    }

    fn tab_input(size: Vec2) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            events: vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        }
    }

    fn pointer_click_input(size: Vec2, pos: Pos2) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        }
    }

    fn has_shallows_focus_ring(shapes: &[egui::epaint::ClippedShape]) -> bool {
        fn check(s: &egui::Shape) -> bool {
            match s {
                egui::Shape::Rect(r) => {
                    r.stroke.color == SHALLOWS && (r.stroke.width - 2.0).abs() < 0.01
                }
                egui::Shape::Vec(v) => v.iter().any(check),
                _ => false,
            }
        }
        shapes.iter().any(|c| check(&c.shape))
    }

    fn sample_cache_finding(title: &str, bytes: u64, root: &Path) -> Finding {
        let mut f = scanned(vec![root.join(title)]);
        f.title = title.into();
        f.bytes = bytes;
        f
    }

    #[test]
    fn escape_cancels_clean_confirm_uninstall_ask_and_directions() {
        let root = PathBuf::from(r"C:\");
        let (mut app, _tx) = bare_app(KnownDirs::default());
        app.drives.push(DriveState {
            info: test_drive(&root),
            tree: DirNode::default(),
            root_files: vec![("hiberfil.sys".into(), 4 * 1024 * 1024 * 1024)],
            status: DriveStatus::Done(1.0),
            denied: vec![],
        });
        let f = sample_cache_finding("Thumbnail and icon cache", 452 * 1024 * 1024, &root);
        app.order[Group::CachesTemp as usize].push(0);
        app.checked.push(true);
        app.outcome.push(None);
        app.findings.push(f);
        app.scans_running = 0;
        app.auto_done = true;

        // 1. Escape cancels CleanState::Confirm and restores focus to dock button.
        app.clean_state = CleanState::Confirm;
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let _ = step(&ctx, frame_input(), &mut app);
        let _ = step(
            &ctx,
            key_input(egui::Key::Escape, egui::Modifiers::NONE),
            &mut app,
        );
        assert!(
            matches!(app.clean_state, CleanState::Idle),
            "Escape should cancel CleanState::Confirm"
        );
        let out = step(&ctx, frame_input(), &mut app);
        assert!(
            ctx.memory(|m| m.has_focus(dock_clean_id())),
            "Escape should restore focus to dock clean button"
        );
        assert!(
            has_shallows_focus_ring(&out.shapes),
            "restored dock button should render a 2 px Shallows focus ring"
        );

        // 2. Escape closes Stage::Ask in uninstall_panel and restores focus to that app's Uninstall link.
        let sample_app = InstalledApp {
            name: "Example Editor".into(),
            publisher: "Example Co".into(),
            removable: true,
            entry: Some(platform::AppEntry {
                machine: false,
                key: "ExampleEditor".into(),
            }),
            ..Default::default()
        };
        app.apps.push(sample_app.clone());
        app.apps_loaded = true;
        app.apps_open = true;
        app.apps_view = vec![AppRow::new(
            sample_app.clone(),
            Some((200 * 1024 * 1024, false)),
            &app.dirs,
            &app.drives,
        )];
        app.uninstall = Some(UninstallJob {
            app: sample_app,
            stage: Stage::Ask,
        });

        let _ = step(&ctx, frame_input(), &mut app);
        let _ = step(
            &ctx,
            key_input(egui::Key::Escape, egui::Modifiers::NONE),
            &mut app,
        );
        assert!(app.uninstall.is_none(), "Escape should close Stage::Ask");
        let out = step(&ctx, frame_input(), &mut app);
        assert!(
            ctx.memory(|m| m.has_focus(uninstall_link_id(0))),
            "Escape should restore focus to the app's Uninstall link"
        );
        assert!(
            has_shallows_focus_ring(&out.shapes),
            "restored Uninstall link should render a 2 px Shallows focus ring"
        );

        // 3. Escape dismisses open directions text in managed_block.
        app.managed_open = true;
        app.directions = Some("Open Terminal as administrator and run: powercfg /h off.");
        let _ = step(
            &ctx,
            key_input(egui::Key::Escape, egui::Modifiers::NONE),
            &mut app,
        );
        assert!(
            app.directions.is_none(),
            "Escape should dismiss open directions text"
        );
    }

    #[test]
    fn f5_and_ctrl_r_trigger_scan_again_only_when_allowed() {
        let root = PathBuf::from(r"C:\");
        let (_events_tx, events) = std::sync::mpsc::channel();
        let (commands, commands_rx) = std::sync::mpsc::channel();
        let scan = Scan {
            events,
            commands,
            cancel: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Progress::default()),
        };
        let mut app = MopperApp::with(scan, KnownDirs::default());
        app.drives.push(DriveState {
            info: test_drive(&root),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(1.0),
            denied: vec![],
        });
        let ctx = egui::Context::default();
        setup_style(&ctx);

        // Not allowed while a scan is running.
        app.scans_running = 1;
        let _ = step(
            &ctx,
            key_input(egui::Key::F5, egui::Modifiers::NONE),
            &mut app,
        );
        assert!(
            !app.restarting,
            "F5 must not restart while a scan is running"
        );
        let _ = step(
            &ctx,
            key_input(egui::Key::R, egui::Modifiers::COMMAND),
            &mut app,
        );
        assert!(
            !app.restarting,
            "Ctrl+R must not restart while a scan is running"
        );
        assert!(
            commands_rx.try_recv().is_err(),
            "no ScanAgain command should be sent while busy"
        );

        // Allowed once idle: F5 triggers scan_again.
        app.scans_running = 0;
        assert!(app.can_scan_again());
        let _ = step(
            &ctx,
            key_input(egui::Key::F5, egui::Modifiers::NONE),
            &mut app,
        );
        assert!(app.restarting, "F5 should trigger scan_again when allowed");
        assert!(
            matches!(commands_rx.try_recv(), Ok(Command::Rescan)),
            "F5 should send Command::Rescan"
        );

        // Reset and verify Ctrl+R triggers scan_again.
        app.restarting = false;
        app.scans_running = 0;
        assert!(app.can_scan_again());
        let _ = step(
            &ctx,
            key_input(egui::Key::R, egui::Modifiers::COMMAND),
            &mut app,
        );
        assert!(
            app.restarting,
            "Ctrl+R should trigger scan_again when allowed"
        );
        assert!(
            matches!(commands_rx.try_recv(), Ok(Command::Rescan)),
            "Ctrl+R should send Command::Rescan"
        );
    }

    #[test]
    fn accesskit_nodes_expose_roles_labels_and_states() {
        use egui::accesskit::{Role, Toggled};

        let root = PathBuf::from(r"C:\");
        let (mut app, _tx) = bare_app(KnownDirs::default());
        app.drives.push(DriveState {
            info: test_drive(&root),
            tree: DirNode::default(),
            root_files: vec![("hiberfil.sys".into(), 4 * 1024 * 1024 * 1024)],
            status: DriveStatus::Done(1.0),
            denied: vec![],
        });
        let f0 = sample_cache_finding("Thumbnail and icon cache", 452 * 1024 * 1024, &root);
        let f1 = sample_cache_finding("DirectX shader cache", 2 * 1024 * 1024 * 1024, &root);
        app.order[Group::CachesTemp as usize].extend([0, 1]);
        app.checked.extend([true, false]); // mixed group state
        app.outcome.extend([None, None]);
        app.findings.extend([f0, f1]);
        app.apps.push(InstalledApp {
            name: "Example App".into(),
            publisher: "Example Co".into(),
            removable: true,
            entry: Some(platform::AppEntry {
                machine: false,
                key: "ExampleApp".into(),
            }),
            ..Default::default()
        });
        app.apps_loaded = true;
        app.scans_running = 0;
        app.auto_done = true;
        app.clean_state = CleanState::Confirm;

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        setup_style(&ctx);
        let out = step(&ctx, frame_input(), &mut app);
        let update = out
            .platform_output
            .accesskit_update
            .expect("AccessKit tree update should be emitted");
        let nodes: Vec<&egui::accesskit::Node> = update.nodes.iter().map(|(_, n)| n).collect();

        // Group checkbox: Role::CheckBox, Toggled::Mixed
        assert!(
            nodes.iter().any(|n| n.role() == Role::CheckBox
                && n.label()
                    .is_some_and(|l| l.contains("verified caches & temporary files"))
                && n.toggled() == Some(Toggled::Mixed)),
            "group checkbox should expose Role::CheckBox and Toggled::Mixed"
        );
        // Checked finding checkbox
        assert!(
            nodes.iter().any(|n| n.role() == Role::CheckBox
                && n.label() == Some("Select Thumbnail and icon cache")
                && n.toggled() == Some(Toggled::True)),
            "checked finding checkbox should expose name and Toggled::True"
        );
        // Unchecked finding checkbox
        assert!(
            nodes.iter().any(|n| n.role() == Role::CheckBox
                && n.label() == Some("Select DirectX shader cache")
                && n.toggled() == Some(Toggled::False)),
            "unchecked finding checkbox should expose name and Toggled::False"
        );
        // Disclosure cards: Role::DisclosureTriangle and is_expanded() == Some(false)
        assert!(
            nodes.iter().any(|n| n.role() == Role::DisclosureTriangle
                && n.label().is_some_and(|l| l.contains("Windows-managed storage"))
                && n.is_expanded() == Some(false)),
            "Windows-managed storage card should expose Role::DisclosureTriangle and expanded=false"
        );
        assert!(
            nodes.iter().any(|n| n.role() == Role::DisclosureTriangle
                && n.label().is_some_and(|l| l.contains("Installed apps"))
                && n.is_expanded() == Some(false)),
            "Installed apps card should expose Role::DisclosureTriangle and expanded=false"
        );
        // Dock confirmation buttons: Cancel and Delete ... for good
        assert!(
            nodes
                .iter()
                .any(|n| n.role() == Role::Button && n.label() == Some("Cancel")),
            "dock Cancel button should expose Role::Button"
        );
        assert!(
            nodes.iter().any(|n| n.role() == Role::Button
                && n.label()
                    .is_some_and(|l| l.starts_with("Delete ") && l.ends_with("for good"))),
            "dock Delete confirmation button should expose Role::Button with its label"
        );
    }

    fn idle_input(size: Vec2) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        }
    }

    fn run_frame(
        ctx: &egui::Context,
        input: egui::RawInput,
        draw: impl FnMut(&mut Ui),
    ) -> egui::FullOutput {
        let mut out = ctx.run_ui(input, draw);
        out.textures_delta.clear();
        out
    }

    /// The SHALLOWS focus ring meets WCAG 2.2 SC 1.4.11 (>= 3.0:1) against
    /// every Water surface and filled button color.
    #[test]
    fn focus_ring_color_meets_wcag_non_text_contrast() {
        for (name, bg) in [
            ("WATER", WATER),
            ("ABYSS", ABYSS),
            ("DEEP", DEEP),
            ("CURRENT", CURRENT),
        ] {
            let ratio = contrast_ratio(SHALLOWS, bg);
            assert!(
                ratio >= 3.0,
                "SHALLOWS focus ring on {name} contrast {ratio:.2}:1 is below 3.0:1"
            );
        }
    }

    /// Pressing Tab activates keyboard focus mode and paints a 2 px SHALLOWS
    /// focus ring; a pointer click clears keyboard focus mode and suppresses
    /// the ring until the next keyboard navigation event; programmatic focus
    /// changes without a pointer press also enable keyboard focus mode.
    #[test]
    fn focus_ring_tracks_keyboard_pointer_and_programmatic_modality() {
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let size = Vec2::new(600.0, 200.0);
        let draw_controls = |ui: &mut Ui| {
            update_keyboard_focus_mode(ui.ctx());
            ui.horizontal(|ui| {
                button(ui, "Clean now", true, true);
                button(ui, "Disabled", true, false);
                link(ui, "Show in Explorer", 13.0);
                chip(ui, "C: 100 GB free", true);
            });
        };

        // Frame 1: initial draw has no keyboard focus mode and no focus ring.
        let out = run_frame(&ctx, idle_input(size), draw_controls);
        assert!(!keyboard_focus_active(&ctx));
        assert!(
            focus_rings(&out).is_empty(),
            "no focus ring before keyboard navigation"
        );

        // Frame 2: Tab activates keyboard focus mode and paints a SHALLOWS ring.
        let out = run_frame(&ctx, tab_input(size), draw_controls);
        assert!(keyboard_focus_active(&ctx));
        let rings = focus_rings(&out);
        assert_eq!(rings.len(), 1, "Tab should paint exactly one focus ring");
        assert_eq!(
            rings[0].2,
            CornerRadius::same(8),
            "filled button ring should match 8 px radius"
        );

        // Frame 3: idle frame preserves keyboard focus mode and the ring.
        let out = run_frame(&ctx, idle_input(size), draw_controls);
        assert!(keyboard_focus_active(&ctx));
        assert_eq!(focus_rings(&out).len(), 1);

        // Frame 4: pointer click clears keyboard focus mode and suppresses the ring.
        let out = run_frame(
            &ctx,
            pointer_click_input(size, Pos2::new(10.0, 10.0)),
            draw_controls,
        );
        assert!(!keyboard_focus_active(&ctx));
        assert!(
            focus_rings(&out).is_empty(),
            "pointer click should suppress focus ring"
        );

        // Frame 5: another Tab turns keyboard focus mode back on and skips the
        // disabled button (Sense::hover()), moving focus to the link.
        let out = run_frame(&ctx, tab_input(size), draw_controls);
        assert!(keyboard_focus_active(&ctx));
        let rings = focus_rings(&out);
        assert_eq!(
            rings.len(),
            1,
            "Tab after pointer click should restore focus ring"
        );
        assert_eq!(
            rings[0].2,
            CornerRadius::same(4),
            "disabled button should be skipped; link gets 4 px radius ring"
        );

        // Frame 6: clear with pointer, then advance an idle frame and move
        // focus programmatically (simulating voice/switch assistive tech).
        let _ = run_frame(
            &ctx,
            pointer_click_input(size, Pos2::new(10.0, 10.0)),
            draw_controls,
        );
        assert!(!keyboard_focus_active(&ctx));
        let _ = run_frame(&ctx, idle_input(size), draw_controls);
        let first_id = {
            let mut id = None;
            let _ = run_frame(&ctx, idle_input(size), |ui| {
                update_keyboard_focus_mode(ui.ctx());
                let (r, resp) = ui.allocate_exact_size(Vec2::new(80.0, 32.0), Sense::click());
                paint_focus_ring(ui, r, 6.0, &resp);
                id = Some(resp.id);
            });
            id.unwrap()
        };
        ctx.memory_mut(|m| m.request_focus(first_id));
        let out = run_frame(&ctx, idle_input(size), |ui| {
            update_keyboard_focus_mode(ui.ctx());
            let (r, resp) = ui.allocate_exact_size(Vec2::new(80.0, 32.0), Sense::click());
            paint_focus_ring(ui, r, 6.0, &resp);
        });
        assert!(
            keyboard_focus_active(&ctx),
            "programmatic focus change without pointer should enable keyboard focus mode"
        );
        assert_eq!(focus_rings(&out).len(), 1);
    }

    /// Disabled controls (`Sense::hover()`) never take focus or paint a focus
    /// ring, while nested interactive controls (`row()` vs checkbox, and
    /// `other_drives()` card vs Scan link) paint distinct focus bounds.
    #[test]
    fn focus_ring_skips_disabled_controls_and_distinguishes_nested_bounds() {
        let (mut app, tx) = bare_app(KnownDirs::default());
        tx.send(ScanEvent::Drives(vec![
            test_drive(std::path::Path::new(r"C:\")),
            Drive {
                root: PathBuf::from(r"D:\"),
                label: "Data".into(),
                kind: DriveKind::Internal,
                total: 1 << 30,
                free: 512 << 20,
                recycle_bin: 0,
                bus: None,
                hotplug: None,
            },
        ]))
        .unwrap();
        app.drain_events();
        let make_finding = |title: &str, rule: Option<&'static str>, path: &str| Finding {
            group: Group::CachesTemp,
            title: title.into(),
            app: "Test".into(),
            paths: vec![PathBuf::from(path)],
            bytes: 200 * 1024 * 1024,
            files: 10,
            newest: 0,
            confidence: Confidence::Verified,
            action: Action::DeleteNow,
            consequence: "Rebuilt when needed.".into(),
            evidence: vec![],
            personal: vec![],
            inside: vec![],
            preselect: true,
            rebuilt: true,
            rule,
            scope: Scope::default(),
            seen: vec![],
            measured_at: 0,
            unreadable: 0,
            exclude: vec![],
            denied: vec![],
            left_by: None,
        };
        let held_rule = crate::rules::RULES
            .iter()
            .find(|r| !r.hold.is_empty())
            .map(|r| r.id);
        let selectable = make_finding("Selectable cache", None, r"C:\cache");
        let non_selectable = make_finding("Non-selectable item", held_rule, r"C:\held");
        assert!(selectable.selectable());
        assert!(!non_selectable.selectable());
        app.findings = vec![selectable, non_selectable];
        app.checked = vec![false, false];
        app.outcome = vec![None, None];

        // 1. Disabled Clean button in dock() (nothing checked -> Sense::hover())
        //    must not receive focus or paint a focus ring on Tab.
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let size = Vec2::new(900.0, 80.0);
        let _ = run_frame(&ctx, idle_input(size), |ui| {
            update_keyboard_focus_mode(ui.ctx());
            app.dock(ui, &mut Clicks::default());
        });
        let out = run_frame(&ctx, tab_input(size), |ui| {
            update_keyboard_focus_mode(ui.ctx());
            app.dock(ui, &mut Clicks::default());
        });
        assert!(
            focus_rings(&out).is_empty(),
            "disabled dock Clean button must not paint a focus ring"
        );

        // 2. Nested controls in row(): checkbox b.expand(3.0) (24x24) first, then wide row rect.
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let size = Vec2::new(800.0, 200.0);
        let _ = run_frame(&ctx, idle_input(size), |ui| {
            update_keyboard_focus_mode(ui.ctx());
            app.row(ui, 0, &mut Clicks::default(), false);
        });
        let out_cb = run_frame(&ctx, tab_input(size), |ui| {
            update_keyboard_focus_mode(ui.ctx());
            app.row(ui, 0, &mut Clicks::default(), false);
        });
        let cb_rings = focus_rings(&out_cb);
        assert_eq!(cb_rings.len(), 1);
        assert!(
            (cb_rings[0].1.width() - 24.0).abs() < 0.5
                && (cb_rings[0].1.height() - 24.0).abs() < 0.5,
            "first Tab focuses the 24x24 checkbox ring: {:?}",
            cb_rings[0].1
        );

        let out_row = run_frame(&ctx, tab_input(size), |ui| {
            update_keyboard_focus_mode(ui.ctx());
            app.row(ui, 0, &mut Clicks::default(), false);
        });
        let row_rings = focus_rings(&out_row);
        assert_eq!(row_rings.len(), 1);
        assert!(
            row_rings[0].1.width() > 200.0,
            "second Tab focuses the wide finding row rect: {:?}",
            row_rings[0].1
        );
        assert_ne!(cb_rings[0].1, row_rings[0].1);

        // 2b. Non-selectable finding row (index 1) has Sense::hover() for its
        //     checkbox, so Tab 1 focuses the row, Tab 2 has no second focusable
        //     widget (wraps out of focus instead of focusing a checkbox), and
        //     Tab 3 wraps back to the row.
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let _ = run_frame(&ctx, idle_input(size), |ui| {
            update_keyboard_focus_mode(ui.ctx());
            app.row(ui, 1, &mut Clicks::default(), false);
        });
        let tab1 = focus_rings(&run_frame(&ctx, tab_input(size), |ui| {
            update_keyboard_focus_mode(ui.ctx());
            app.row(ui, 1, &mut Clicks::default(), false);
        }));
        assert_eq!(tab1.len(), 1);
        assert!(
            tab1[0].1.width() > 200.0,
            "Tab 1 focuses the wide row rect: {:?}",
            tab1[0].1
        );
        let tab2 = focus_rings(&run_frame(&ctx, tab_input(size), |ui| {
            update_keyboard_focus_mode(ui.ctx());
            app.row(ui, 1, &mut Clicks::default(), false);
        }));
        assert!(
            tab2.is_empty(),
            "non-selectable row must not have a focusable checkbox: {tab2:?}"
        );
        let tab3 = focus_rings(&run_frame(&ctx, tab_input(size), |ui| {
            update_keyboard_focus_mode(ui.ctx());
            app.row(ui, 1, &mut Clicks::default(), false);
        }));
        assert_eq!(tab3.len(), 1);
        assert!(
            tab3[0].1.width() > 200.0,
            "Tab 3 wraps back to the wide row rect: {:?}",
            tab3[0].1
        );

        // 3. Nested controls in other_drives(): card rect vs 48x24 Scan link.
        app.drives[1].status = DriveStatus::NotScanned;
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let size = Vec2::new(300.0, 120.0);
        let _ = run_frame(&ctx, idle_input(size), |ui| {
            update_keyboard_focus_mode(ui.ctx());
            app.other_drives(ui, &mut Clicks::default());
        });
        let out_card = run_frame(&ctx, tab_input(size), |ui| {
            update_keyboard_focus_mode(ui.ctx());
            app.other_drives(ui, &mut Clicks::default());
        });
        let card_rings = focus_rings(&out_card);
        assert_eq!(card_rings.len(), 1);
        assert!(card_rings[0].1.width() > 200.0 && (card_rings[0].1.height() - 44.0).abs() < 0.5);

        let out_scan = run_frame(&ctx, tab_input(size), |ui| {
            update_keyboard_focus_mode(ui.ctx());
            app.other_drives(ui, &mut Clicks::default());
        });
        let scan_rings = focus_rings(&out_scan);
        assert_eq!(scan_rings.len(), 1);
        assert!(
            (scan_rings[0].1.width() - 48.0).abs() < 0.5
                && (scan_rings[0].1.height() - 24.0).abs() < 0.5
        );
        assert_ne!(card_rings[0].1, scan_rings[0].1);
    }

    /// Tabbing through `left_column` and `checklist` keeps the focused item
    /// visible inside its `ScrollArea` without clipping the 2 px focus ring.
    #[test]
    fn tabbing_in_scroll_areas_keeps_focus_ring_unclipped() {
        let (mut app, tx) = bare_app(KnownDirs::default());
        let mut d = test_drive(std::path::Path::new(r"C:\"));
        d.free = 200 << 20;
        tx.send(ScanEvent::Drives(vec![d])).unwrap();
        app.drain_events();
        app.auto_done = true;
        app.apps_loaded = true;
        for idx in 0..16 {
            app.findings.push(Finding {
                group: Group::CachesTemp,
                title: format!("Cache item {idx}"),
                app: "Test".into(),
                paths: vec![PathBuf::from(format!(r"C:\cache_{idx}"))],
                bytes: 200 * 1024 * 1024,
                files: 5,
                newest: 0,
                confidence: Confidence::Verified,
                action: Action::DeleteNow,
                consequence: "Rebuilt when needed.".into(),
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
            });
            app.order[Group::CachesTemp as usize].push(idx);
            app.checked.push(true);
            app.outcome.push(None);
            app.order[Group::CachesTemp as usize].push(idx);
        }

        let ctx = egui::Context::default();
        setup_style(&ctx);
        // Wide enough for the two-column layout, short enough to force scrolling.
        let size = Vec2::new(1280.0, 420.0);
        let _ = run_frame(&ctx, idle_input(size), |ui| app.draw(ui));

        let mut saw_ring = 0usize;
        let mut t = 0.0f64;
        for _ in 0..20 {
            t += 0.5;
            let mut tab = tab_input(size);
            tab.time = Some(t);
            let _ = run_frame(&ctx, tab, |ui| app.draw(ui));
            // Advance past ScrollArea's scroll-to-rect animation so scrolling settles.
            t += 0.5;
            let mut idle = idle_input(size);
            idle.time = Some(t);
            let _ = run_frame(&ctx, idle, |ui| app.draw(ui));
            t += 0.5;
            let mut idle2 = idle_input(size);
            idle2.time = Some(t);
            let settled = run_frame(&ctx, idle2, |ui| app.draw(ui));
            let rings = focus_rings(&settled);
            if let Some((clip, rect, _)) = rings.first() {
                saw_ring += 1;
                let outer = rect.expand(2.0);
                assert!(
                    clip.min.x <= outer.min.x + 0.5
                        && clip.max.x >= outer.max.x - 0.5
                        && clip.min.y <= outer.min.y + 0.5
                        && clip.max.y >= outer.max.y - 0.5,
                    "2 px focus ring {outer:?} was clipped by {clip:?}"
                );
            }
        }
        assert!(
            saw_ring >= 10,
            "expected focus rings while tabbing through scrollable UI, saw {saw_ring}"
        );
    }

    fn dir_node(name: &str, bytes: u64, children: Vec<DirNode>) -> DirNode {
        DirNode {
            name: name.into(),
            bytes,
            children,
            ..Default::default()
        }
    }

    fn app_with_tree(tree: DirNode) -> MopperApp {
        let (mut app, _tx) = bare_app(KnownDirs::default());
        app.scans_running = 0;
        app.drives.push(DriveState {
            info: test_drive(std::path::Path::new(r"C:\")),
            tree,
            root_files: vec![],
            status: DriveStatus::Done(0.0),
            denied: vec![],
        });
        app
    }

    #[test]
    fn depth_three_folder_rows_have_no_disclosure_triangle_and_ignore_clicks() {
        let tree = dir_node(
            r"C:\",
            200 << 30,
            vec![dir_node(
                "Users",
                150 << 30,
                vec![dir_node(
                    "alex",
                    140 << 30,
                    vec![dir_node(
                        "AppData",
                        56 << 30,
                        vec![
                            dir_node("Local", 42 << 30, vec![dir_node("Temp", 10 << 30, vec![])]),
                            dir_node("Roaming", 11 << 30, vec![]),
                            dir_node("LocalLow", 2 << 30, vec![]),
                        ],
                    )],
                )],
            )],
        );
        let mut app = app_with_tree(tree);
        app.open_folder = vec!["Users".into(), "alex".into(), "AppData".into()];

        let texts = painted(|ui| {
            ui.set_width(198.0);
            app.largest(ui, &app.drives[0], &mut Clicks::default());
        });
        assert!(texts.iter().any(|t| t == "Local"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "Roaming"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "LocalLow"), "{texts:?}");
        assert!(
            !texts.iter().any(|t| t == "Temp"),
            "depth-4 child should never expand: {texts:?}"
        );

        let shapes = painted_shapes(|ui| {
            ui.set_width(198.0);
            app.largest(ui, &app.drives[0], &mut Clicks::default());
        });
        let triangles = shapes
            .iter()
            .filter(|s| matches!(s, egui::Shape::Mesh(_)) || matches!(s, egui::Shape::Path(_)))
            .count();
        // `egui::Shape::convex_polygon` is a `Shape::Path` with 3 points and MIST fill.
        let disclosure_triangles = shapes
            .iter()
            .filter(|s| matches!(s, egui::Shape::Path(p) if p.points.len() == 3 && p.fill == MIST))
            .count();
        assert_eq!(
            disclosure_triangles, 3,
            "only Users, alex, and AppData should paint disclosure triangles (total mesh/path={triangles})"
        );

        // Even if a user clicks on the depth-3 Local row, it must not emit a folder click.
        let mut local_rect = None;
        for shape in &shapes {
            if let egui::Shape::Text(t) = shape {
                if t.galley.text() == "Local" {
                    local_rect = Some(Rect::from_min_size(t.pos, t.galley.size()));
                }
            }
        }
        let pos = local_rect.expect("Local text rect").center();
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let mut clicks = Clicks::default();
        let press = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let mut out = ctx.run_ui(press, |ui| {
            ui.set_width(198.0);
            app.largest(ui, &app.drives[0], &mut clicks);
        });
        out.textures_delta.clear();
        let release = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let mut out = ctx.run_ui(release, |ui| {
            ui.set_width(198.0);
            app.largest(ui, &app.drives[0], &mut clicks);
        });
        out.textures_delta.clear();
        assert!(
            clicks.folder.is_none(),
            "clicking depth-3 row must not trigger folder click"
        );
    }

    #[test]
    fn largest_root_and_subfolder_show_more_links_toggle_and_reset() {
        let subfolders: Vec<DirNode> = (1..=10)
            .map(|i| dir_node(&format!("Sub{i}"), (11 - i) << 30, vec![]))
            .collect();
        let roots: Vec<DirNode> = vec![
            dir_node("Users", 100 << 30, subfolders),
            dir_node("Windows", 80 << 30, vec![]),
            dir_node("Program Files", 60 << 30, vec![]),
            dir_node("ProgramData", 40 << 30, vec![]),
            dir_node("Games", 20 << 30, vec![]),
            dir_node("Extra1", 3 << 30, vec![]),
            dir_node("Extra2", 2 << 30, vec![]),
            dir_node("Extra3", 1 << 30, vec![]),
        ];
        let mut app = app_with_tree(dir_node(r"C:\", 306 << 30, roots));
        app.drives.push(DriveState {
            info: test_drive(std::path::Path::new(r"D:\")),
            tree: dir_node(r"D:\", 0, vec![]),
            root_files: vec![],
            status: DriveStatus::Done(0.0),
            denied: vec![],
        });

        // Root list starts truncated at 5 with "Show 3 more · 6.00 GB".
        let collapsed = painted(|ui| {
            ui.set_width(198.0);
            app.largest(ui, &app.drives[0], &mut Clicks::default());
        });
        assert!(collapsed.iter().any(|t| t == "Games"), "{collapsed:?}");
        assert!(!collapsed.iter().any(|t| t == "Extra1"), "{collapsed:?}");
        assert!(
            collapsed.iter().any(|t| t == "Show 3 more · 6.00 GB"),
            "{collapsed:?}"
        );

        // Toggling largest_all reveals all 8 root entries and switches link to "Show fewer".
        app.apply(Clicks {
            largest_all: true,
            ..Default::default()
        });
        let expanded = painted(|ui| {
            ui.set_width(198.0);
            app.largest(ui, &app.drives[0], &mut Clicks::default());
        });
        assert!(expanded.iter().any(|t| t == "Extra1"), "{expanded:?}");
        assert!(expanded.iter().any(|t| t == "Extra3"), "{expanded:?}");
        assert!(expanded.iter().any(|t| t == "Show fewer"), "{expanded:?}");

        // Open Users: subfolder list starts truncated at 6 with "Show 4 more · 10.0 GB" (4+3+2+1 GiB).
        app.open_folder = vec!["Users".into()];
        let sub_collapsed = painted(|ui| {
            ui.set_width(198.0);
            app.largest(ui, &app.drives[0], &mut Clicks::default());
        });
        assert!(
            sub_collapsed.iter().any(|t| t == "Sub6"),
            "{sub_collapsed:?}"
        );
        assert!(
            !sub_collapsed.iter().any(|t| t == "Sub7"),
            "{sub_collapsed:?}"
        );
        assert!(
            sub_collapsed.iter().any(|t| t == "Show 4 more · 10.0 GB"),
            "{sub_collapsed:?}"
        );

        // Toggling folder_children_all for Users reveals Sub7..Sub10 and shows "Show fewer".
        app.apply(Clicks {
            folder_children_all: Some(vec!["Users".into()]),
            ..Default::default()
        });
        let sub_expanded = painted(|ui| {
            ui.set_width(198.0);
            app.largest(ui, &app.drives[0], &mut Clicks::default());
        });
        assert!(
            sub_expanded.iter().any(|t| t == "Sub10"),
            "{sub_expanded:?}"
        );
        assert_eq!(
            sub_expanded
                .iter()
                .filter(|t| t.as_str() == "Show fewer")
                .count(),
            2,
            "{sub_expanded:?}"
        );

        // If a drive scan drops counts to <= 5 / <= 6 while expanded, hide the toggle links automatically.
        app.drives[0].tree.children[0].children.truncate(6);
        app.drives[0].tree.children.truncate(5);
        let shrunk = painted(|ui| {
            ui.set_width(198.0);
            app.largest(ui, &app.drives[0], &mut Clicks::default());
        });
        assert!(
            !shrunk
                .iter()
                .any(|t| t == "Show fewer" || t.contains(" more · ")),
            "{shrunk:?}"
        );

        // Switching drives resets largest_all and folder_children_all.
        assert!(app.largest_all);
        assert!(!app.folder_children_all.is_empty());
        app.apply(Clicks {
            drive: Some(1),
            ..Default::default()
        });
        assert!(!app.largest_all);
        assert!(app.folder_children_all.is_empty());
        assert!(app.open_folder.is_empty());

        // scan_again also resets both expansion states.
        app.largest_all = true;
        app.folder_children_all.insert(vec!["Users".into()]);
        app.apply(Clicks {
            scan_again: true,
            ..Default::default()
        });
        assert!(!app.largest_all);
        assert!(app.folder_children_all.is_empty());
    }

    fn a11y_tree_at(
        ctx: &egui::Context,
        time: f64,
        draw: impl FnMut(&mut Ui),
    ) -> egui::accesskit::TreeUpdate {
        ctx.enable_accesskit();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 1200.0))),
            time: Some(time),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, draw);
        out.textures_delta.clear();
        out.platform_output
            .accesskit_update
            .expect("accesskit update must be present")
    }

    fn a11y_tree(draw: impl FnMut(&mut Ui)) -> egui::accesskit::TreeUpdate {
        let ctx = egui::Context::default();
        setup_style(&ctx);
        a11y_tree_at(&ctx, 0.0, draw)
    }

    fn find_a11y(
        tree: &egui::accesskit::TreeUpdate,
        pred: impl Fn(&egui::accesskit::Node) -> bool,
    ) -> &egui::accesskit::Node {
        tree.nodes
            .iter()
            .find_map(|(_, n)| pred(n).then_some(n))
            .unwrap_or_else(|| {
                let summary: Vec<_> = tree
                    .nodes
                    .iter()
                    .map(|(_, n)| (n.role(), n.label().map(sp)))
                    .collect();
                panic!("expected AccessKit node not found; saw {summary:?}");
            })
    }

    #[test]
    fn a11y_header_status_throttling_and_scan_again_button() {
        let (mut app, tx) = bare_app(KnownDirs::default());
        tx.send(ScanEvent::Drives(vec![test_drive(Path::new(r"C:\"))]))
            .unwrap();
        app.drain_events();
        app.drives[0].status = DriveStatus::Scanning(Instant::now());
        app.scan.progress.counters.files.store(100, Relaxed);

        let ctx = egui::Context::default();
        setup_style(&ctx);

        let t0 = a11y_tree_at(&ctx, 0.0, |ui| app.header(ui, &mut Clicks::default()));
        let s0 = find_a11y(&t0, |n| n.role() == a11y::Role::Status);
        assert_eq!(s0.live(), Some(a11y::Live::Polite));
        assert!(s0.is_live_atomic());
        assert!(
            s0.label().unwrap().contains("100 files"),
            "{:?}",
            s0.label()
        );

        // High-frequency file count change within 3s is held.
        app.scan.progress.counters.files.store(450, Relaxed);
        let t1 = a11y_tree_at(&ctx, 1.0, |ui| app.header(ui, &mut Clicks::default()));
        let s1 = find_a11y(&t1, |n| n.role() == a11y::Role::Status);
        assert!(
            s1.label().unwrap().contains("100 files"),
            "expected throttled status, got {:?}",
            s1.label()
        );

        // Milestone after >= 3s is announced.
        let t2 = a11y_tree_at(&ctx, 3.5, |ui| app.header(ui, &mut Clicks::default()));
        let s2 = find_a11y(&t2, |n| n.role() == a11y::Role::Status);
        assert!(
            s2.label().unwrap().contains("450 files"),
            "{:?}",
            s2.label()
        );

        // Phase change to Done announces immediately and exposes Scan again button.
        app.drives[0].status = DriveStatus::Done(4.0);
        app.drives[0].tree.files = 900;
        app.scans_running = 0;
        app.auto_done = true;
        let t3 = a11y_tree_at(&ctx, 3.7, |ui| app.header(ui, &mut Clicks::default()));
        let s3 = find_a11y(&t3, |n| n.role() == a11y::Role::Status);
        assert!(
            s3.label().unwrap().contains("900 files"),
            "{:?}",
            s3.label()
        );
        let scan_again = find_a11y(&t3, |n| {
            n.role() == a11y::Role::Button && n.label() == Some("Scan again")
        });
        assert!(!scan_again.is_disabled());
    }

    fn test_finding(
        title: &str,
        consequence: &str,
        rule: Option<&'static str>,
        bytes: u64,
        path: &str,
    ) -> Finding {
        Finding {
            group: Group::CachesTemp,
            title: title.into(),
            app: title.into(),
            paths: vec![PathBuf::from(path)],
            bytes,
            files: 10,
            newest: 0,
            confidence: Confidence::Verified,
            action: Action::DeleteNow,
            consequence: consequence.into(),
            evidence: vec![],
            personal: vec![],
            inside: vec![],
            preselect: true,
            rebuilt: true,
            rule,
            scope: Scope::default(),
            seen: vec![],
            measured_at: 0,
            unreadable: 0,
            exclude: vec![],
            denied: vec![],
            left_by: None,
        }
    }

    /// All tooltip-bearing controls in header, dock, app_row, folder_detail,
    /// row, and folder_row accept keyboard focus, paint SHALLOWS focus rings,
    /// open tooltips, and disabled controls never activate on Enter/Space.
    #[test]
    fn all_tooltip_sites_focus_and_disabled_controls_never_activate() {
        // 1. Header safety pill
        {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            let (app, _tx) = bare_app(KnownDirs::default());
            let run = |events: Vec<egui::Event>| {
                let mut clicks = Clicks::default();
                let shapes = run_ui_settled(&ctx, events, |ui| {
                    ui.allocate_ui(Vec2::new(1180.0, 48.0), |ui| app.header(ui, &mut clicks));
                });
                (shapes, clicks)
            };
            run(vec![]);
            // During a scan, Stop precedes the safety pill in reading order.
            let (stop, clicks) = run(vec![tooltip_key_event(
                egui::Key::Tab,
                egui::Modifiers::NONE,
            )]);
            assert!(shapes_have_focus_ring(&stop) && !clicks.stop_scan);
            let (shapes, _) = run(vec![tooltip_key_event(
                egui::Key::Tab,
                egui::Modifiers::NONE,
            )]);
            assert!(
                shapes_have_focus_ring(&shapes),
                "header pill should show SHALLOWS focus ring"
            );
            assert!(
                shapes_contain_text(&shapes, "Recycle Bin")
                    || shapes_contain_text(&shapes, "thumbnail and icon cache"),
                "header pill should open safety tooltip on focus, got {:?}",
                shape_texts(&shapes),
            );
        }

        // 2. Disabled dock Clean button (later-build finding) & disabled Scan again button
        {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            let root = PathBuf::from(r"C:\");
            // `rule: None` means selectable, not cleanable by this build -> `sel.later() > 0`
            let f = test_finding(
                "Later build cache",
                "Rebuilt.",
                None,
                500_000_000,
                &root.join("cache").to_string_lossy(),
            );
            let mut app = app_with(KnownDirs::default(), root, f);
            app.last_clean = Some(Cleaned {
                first_issue: None,
                drive: 0,
                deleted: 100,
                recycled: 0,
                left: 0,
                problems: 0,
                refused: 0,
                stopped: false,
            });
            app.scans_running = 1; // disables Scan again

            let run = |events: Vec<egui::Event>| {
                let mut clicks = Clicks::default();
                let shapes = run_ui_settled(&ctx, events, |ui| {
                    ui.allocate_ui(Vec2::new(1180.0, 64.0), |ui| app.dock(ui, &mut clicks));
                });
                (shapes, clicks)
            };
            run(vec![]);

            // Tab 1 -> disabled Scan again button
            let (shapes, _) = run(vec![tooltip_key_event(
                egui::Key::Tab,
                egui::Modifiers::NONE,
            )]);
            assert!(
                shapes_have_focus_ring(&shapes),
                "disabled Scan again button should show focus ring"
            );
            assert!(
                shapes_contain_text(&shapes, "Available once the scan that's running finishes."),
                "disabled Scan again button should open tooltip on focus"
            );
            let (_, clicks_enter) = run(vec![tooltip_key_event(
                egui::Key::Enter,
                egui::Modifiers::NONE,
            )]);
            let (_, clicks_space) = run(vec![tooltip_key_event(
                egui::Key::Space,
                egui::Modifiers::NONE,
            )]);
            assert!(
                !clicks_enter.scan_again && !clicks_space.scan_again,
                "disabled Scan again must never activate"
            );

            // Tab 2 -> disabled Clean button
            let (shapes, _) = run(vec![tooltip_key_event(
                egui::Key::Tab,
                egui::Modifiers::NONE,
            )]);
            assert!(
                shapes_have_focus_ring(&shapes),
                "disabled Clean button should show focus ring"
            );
            assert!(
                shapes_contain_text(&shapes, LATER_BUILD),
                "disabled Clean button should open LATER_BUILD tooltip"
            );
            let (_, clicks_enter) = run(vec![tooltip_key_event(
                egui::Key::Enter,
                egui::Modifiers::NONE,
            )]);
            let (_, clicks_space) = run(vec![tooltip_key_event(
                egui::Key::Space,
                egui::Modifiers::NONE,
            )]);
            assert!(
                clicks_enter.clean.is_none() && clicks_space.clean.is_none(),
                "disabled Clean button must never activate"
            );
        }

        // 3. Disabled Uninstall link in app_row (both scanning and busy states)
        {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            let (mut app, _tx) = bare_app(KnownDirs::default());
            let row_item = AppRow::new(
                crate::platform::InstalledApp {
                    name: "Example App".into(),
                    publisher: "Example Co".into(),
                    location: None,
                    source: AppSource::Programs,
                    entry: None,
                    removable: true,
                },
                Some((10_000_000, false)),
                &app.dirs,
                &app.drives,
            );

            let run = |app: &MopperApp, ready: bool, events: Vec<egui::Event>| {
                let mut clicks = Clicks::default();
                let shapes = run_ui_settled(&ctx, events, |ui| {
                    ui.allocate_ui(Vec2::new(720.0, 60.0), |ui| {
                        app.app_row(ui, 0, &row_item, ready, &mut clicks)
                    });
                });
                (shapes, clicks)
            };
            run(&app, false, vec![]);
            let (shapes, _) = run(
                &app,
                false,
                vec![tooltip_key_event(egui::Key::Tab, egui::Modifiers::NONE)],
            );
            assert!(
                shapes_have_focus_ring(&shapes),
                "disabled Uninstall link should show focus ring"
            );
            assert!(shapes_contain_text(
                &shapes,
                "Available once the scan finishes."
            ));
            let (_, clicks) = run(
                &app,
                false,
                vec![tooltip_key_event(egui::Key::Enter, egui::Modifiers::NONE)],
            );
            assert!(
                clicks.uninstall_ask.is_none(),
                "disabled Uninstall link must never activate"
            );

            // Busy state while another app is uninstalling
            let mut other = row_item.app.clone();
            other.name = "Other App".into();
            app.uninstall = Some(UninstallJob {
                app: other,
                stage: Stage::Waiting {
                    checked: Instant::now(),
                    gone: None,
                    process: None,
                    started: Instant::now(),
                    exited: None,
                },
            });
            let (shapes, _) = run(&app, true, vec![]);
            assert!(shapes_contain_text(
                &shapes,
                "Available once the app being uninstalled is done."
            ));
        }

        // 4. small_wrapped without tooltip is not focusable; with tooltip is focusable
        {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            let run = |events: Vec<egui::Event>| {
                let mut plain_id = egui::Id::NULL;
                let mut tip_id = egui::Id::NULL;
                let shapes = run_ui_settled(&ctx, events, |ui| {
                    ui.allocate_ui(Vec2::new(300.0, 120.0), |ui| {
                        plain_id = small_wrapped(ui, "Plain note without tooltip", 0.0).id;
                        tip_id = small_wrapped_tooltip(
                            ui,
                            "Folder explanation.",
                            22.0,
                            Some("Badge\n\nEvidence line"),
                        )
                        .id;
                    });
                });
                (shapes, plain_id, tip_id)
            };
            let (_, plain_id, tip_id) = run(vec![]);
            let (shapes, _, _) = run(vec![tooltip_key_event(
                egui::Key::Tab,
                egui::Modifiers::NONE,
            )]);
            assert!(
                !ctx.memory(|m| m.has_focus(plain_id)),
                "plain small_wrapped must not create a Tab stop"
            );
            assert!(
                ctx.memory(|m| m.has_focus(tip_id)),
                "small_wrapped with tooltip must accept focus"
            );
            assert!(shapes_have_focus_ring(&shapes));
            assert!(shapes_contain_text(&shapes, "Evidence line"));
        }

        // 5. folder_row: non-openable non-truncated skips Tab; non-openable truncated focuses & shows tooltip without activating
        {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            let long_name = "VeryLongFolderNameThatWillDefinitelyBeTruncatedInTheNarrowTreeColumn";
            let run = |events: Vec<egui::Event>| {
                let mut activated = false;
                let shapes = run_ui_settled(&ctx, events, |ui| {
                    ui.allocate_ui(Vec2::new(220.0, 100.0), |ui| {
                        activated |= folder_row(
                            ui,
                            FolderRow {
                                name: "Short",
                                bytes: 1024,
                                partial: false,
                                can_open: false,
                                open: false,
                                openness: 0.0,
                                depth: 0,
                            },
                        );
                        activated |= folder_row(
                            ui,
                            FolderRow {
                                name: long_name,
                                bytes: 2048,
                                partial: false,
                                can_open: false,
                                open: false,
                                openness: 0.0,
                                depth: 0,
                            },
                        );
                    });
                });
                (shapes, activated)
            };
            run(vec![]);
            let (shapes, _) = run(vec![tooltip_key_event(
                egui::Key::Tab,
                egui::Modifiers::NONE,
            )]);
            assert!(
                shapes_have_focus_ring(&shapes),
                "truncated non-openable folder_row should show focus ring"
            );
            assert!(
                shapes_contain_text(&shapes, long_name),
                "truncated folder_row should open full-name tooltip on focus"
            );
            let (_, activated) = run(vec![tooltip_key_event(
                egui::Key::Enter,
                egui::Modifiers::NONE,
            )]);
            assert!(!activated, "non-openable folder_row must never activate");
        }

        // Truncated inspector files expose the full name without becoming clickable.
        {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            let long_name = "VeryLongFolderNameThatWillDefinitelyBeTruncatedInTheNarrowTreeColumn";
            let run = |events: Vec<egui::Event>| {
                let mut activated = false;
                let shapes = run_ui_settled(&ctx, events, |ui| {
                    ui.allocate_ui(Vec2::new(220.0, 100.0), |ui| {
                        activated |= inspect_item_row(ui, "Short", "1 KB", false);
                        activated |= inspect_item_row(ui, long_name, "2 KB", false);
                    });
                });
                (shapes, activated)
            };
            run(vec![]);
            let (shapes, _) = run(vec![tooltip_key_event(
                egui::Key::Tab,
                egui::Modifiers::NONE,
            )]);
            assert!(
                shapes_have_focus_ring(&shapes),
                "truncated non-openable inspector file should show focus ring"
            );
            assert!(
                shapes_contain_text(&shapes, long_name),
                "truncated inspector file should open full-name tooltip on focus"
            );
            let (_, activated) = run(vec![tooltip_key_event(
                egui::Key::Enter,
                egui::Modifiers::NONE,
            )]);
            assert!(
                !activated,
                "non-openable inspector file must never activate"
            );
        }

        // 6. Truncated finding row opens full title tooltip on focus and paints focus ring
        {
            let ctx = egui::Context::default();
            setup_style(&ctx);
            let root = PathBuf::from(r"C:\");
            let long_title =
                "Very Long Finding Title That Will Definitely Be Elided In The Title Column";
            let f = test_finding(
                long_title,
                "Rebuilt.",
                None,
                500_000_000,
                &root.join("cache").to_string_lossy(),
            );
            let app = app_with(KnownDirs::default(), root, f);
            let run = |events: Vec<egui::Event>| {
                let mut clicks = Clicks::default();
                run_ui_settled(&ctx, events, |ui| {
                    ui.allocate_ui(Vec2::new(720.0, 80.0), |ui| {
                        app.row(ui, 0, &mut clicks, false)
                    });
                })
            };
            run(vec![]);
            let shapes = run(vec![tooltip_key_event(
                egui::Key::Tab,
                egui::Modifiers::NONE,
            )]);
            assert!(
                shapes_have_focus_ring(&shapes),
                "finding row should show focus ring"
            );
            assert!(
                shapes_contain_text(&shapes, long_title),
                "truncated finding row should open full title tooltip on focus"
            );
        }
    }

    #[test]
    fn uninstall_stage_note_renders_recovery_action_with_busy_guard() {
        let (mut app, _events) = bare_app(KnownDirs::default());
        app.auto_done = true;
        app.scans_running = 0;
        let app_info = InstalledApp {
            name: "ZzqBroken".into(),
            removable: true,
            ..Default::default()
        };

        // Uninstaller start failure -> Open Installed apps.
        app.os = uninstall::Os {
            start: |_| Err(platform::NotStarted::Failed("file not found".into())),
            listed: |_| true,
            apps: |_| vec![],
        };
        app.uninstall = Some(UninstallJob {
            app: app_info.clone(),
            stage: Stage::Ask,
        });
        app.apply(Clicks {
            uninstall_go: true,
            ..Default::default()
        });
        poll_until(&mut app, |s| matches!(s, Stage::Note { .. }));
        let Some(Stage::Note { action, .. }) = app.uninstall.as_ref().map(|j| &j.stage) else {
            unreachable!()
        };
        assert_eq!(*action, Some(RecoveryAction::Tool(WinTool::InstalledApps)));
        let c_apps = click_text_in(Vec2::new(600.0, 200.0), "Open Installed apps", |ui, c| {
            app.uninstall_panel(ui, c)
        });
        assert_eq!(c_apps.tool, Some(WinTool::InstalledApps));

        // Stopped wait -> Scan again (gated on can_scan_again()).
        app.uninstall = Some(UninstallJob {
            app: app_info.clone(),
            stage: Stage::Waiting {
                checked: Instant::now(),
                gone: None,
                process: None,
                started: Instant::now(),
                exited: None,
            },
        });
        app.apply(Clicks {
            uninstall_stop: true,
            ..Default::default()
        });
        let Some(Stage::Note { action, .. }) = app.uninstall.as_ref().map(|j| &j.stage) else {
            unreachable!()
        };
        assert_eq!(*action, Some(RecoveryAction::ScanAgain));
        let c_scan = click_text_in(Vec2::new(600.0, 200.0), "Scan again", |ui, c| {
            app.uninstall_panel(ui, c)
        });
        assert!(c_scan.scan_again);

        // Busy-state guard: Scan again omitted while a scan is running.
        app.scans_running = 1;
        let busy = painted(|ui| app.uninstall_panel(ui, &mut Clicks::default()));
        assert!(
            !busy.iter().any(|t| t == "Scan again"),
            "must omit Scan again when busy: {busy:?}"
        );
        assert!(busy.iter().any(|t| t == "Close"), "{busy:?}");

        // Failed leftover lookup -> Scan again.
        app.scans_running = 0;
        let panicked = std::thread::spawn(|| -> uninstall::Left { panic!("lookup boom") });
        std::thread::sleep(Duration::from_millis(20));
        app.uninstall = Some(UninstallJob {
            app: app_info,
            stage: Stage::Looking(panicked),
        });
        poll_until(&mut app, |s| matches!(s, Stage::Note { .. }));
        let Some(Stage::Note { action, .. }) = app.uninstall.as_ref().map(|j| &j.stage) else {
            unreachable!()
        };
        assert_eq!(*action, Some(RecoveryAction::ScanAgain));
    }

    #[test]
    fn found_panel_renders_recycle_bin_and_open_details_and_scrolls_row_into_view() {
        let (mut app, _events) = bare_app(KnownDirs::default());
        let root = PathBuf::from(r"C:\");
        app.drives.push(DriveState {
            info: test_drive(&root),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(0.0),
            denied: vec![],
        });
        app.auto_done = true;
        app.scans_running = 0;

        let mut f0 = crate::clean::tests::finding_for(vec![root.join("App0")], "thumbnails");
        f0.group = Group::Leftovers;
        f0.bytes = 5_000_000;
        let mut f1 = crate::clean::tests::finding_for(vec![root.join("App1")], "thumbnails");
        f1.group = Group::Leftovers;
        f1.bytes = 100; // smaller than SMALL_ROW so show_more must expand too

        let mut r0 = Receipt {
            measured: 5_000_000,
            ..Default::default()
        };
        r0.recycled.count = 4;
        r0.recycled.files = 4;
        r0.recycled.bytes = 5_000_000;

        app.findings = vec![f0, f1];
        app.checked = vec![false, false];
        app.outcome = vec![
            Some(Ok(r0)),
            Some(Err(CleanError::Refused(clean::Refused::AppRunning {
                app: "Example".into(),
                exe: "example.exe".into(),
            }))),
        ];
        app.order[Group::Leftovers as usize] = vec![0, 1];
        app.uninstall = Some(UninstallJob {
            app: InstalledApp {
                name: "OldApp".into(),
                removable: true,
                ..Default::default()
            },
            stage: Stage::Found {
                rows: vec![0, 1],
                shared: vec![],
                elsewhere: None,
                stopped: false,
            },
        });

        let vp = Vec2::new(800.0, 400.0);
        let c_bin = click_text_in(vp, "Open Recycle Bin", |ui, c| app.uninstall_panel(ui, c));
        assert_eq!(c_bin.tool, Some(WinTool::RecycleBin));

        let c_details = click_text_in(vp, "Open details", |ui, c| app.uninstall_panel(ui, c));
        assert_eq!(c_details.toggle_open, Some(1));
        assert!(c_details.scroll_to_open);

        app.apply(c_details);
        assert_eq!(app.open_row, Some(1));
        assert_eq!(app.scroll_to_row, Some(1));
        assert!(
            app.show_more[Group::Leftovers as usize],
            "small row must be revealed so it can scroll into view"
        );

        // Clicking Open details when row 1 is already open keeps it open and re-arms scroll.
        app.apply(Clicks {
            toggle_open: Some(1),
            scroll_to_open: true,
            ..Default::default()
        });
        assert_eq!(app.open_row, Some(1));
        assert_eq!(app.scroll_to_row, Some(1));

        // Drawing one full frame consumes the one-shot scroll target.
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1180.0, 760.0))),
                ..Default::default()
            },
            |ui| {
                app.draw(ui);
            },
        );
        out.textures_delta.clear();
        assert_eq!(app.open_row, Some(1));
        assert_eq!(
            app.scroll_to_row, None,
            "one-shot scroll target must clear after drawing"
        );
    }

    #[test]
    fn a11y_dock_buttons_and_live_status_and_alert() {
        let (mut app, tx) = bare_app(KnownDirs::default());
        tx.send(ScanEvent::Drives(vec![test_drive(Path::new(r"C:\"))]))
            .unwrap();
        app.drain_events();
        app.scans_running = 0;
        app.auto_done = true;

        let f = test_finding(
            "Thumbnails",
            "Rebuilt on demand.",
            Some("thumbnails"),
            50 << 20,
            r"C:\Users\u\AppData\Local\Microsoft\Windows\Explorer",
        );
        app.findings.push(f);
        app.checked.push(true);
        app.order[0].push(0);
        app.outcome.push(None);

        // Idle dock: enabled Clean button and polite Status live region.
        let idle = a11y_tree(|ui| app.dock(ui, &mut Clicks::default()));
        let clean = find_a11y(&idle, |n| {
            n.role() == a11y::Role::Button && n.label().is_some_and(|l| l.starts_with("Clean"))
        });
        assert!(!clean.is_disabled());
        let st = find_a11y(&idle, |n| n.role() == a11y::Role::Status);
        assert_eq!(st.live(), Some(a11y::Live::Polite));
        assert!(st.is_live_atomic());

        // Confirm dock: Delete + Cancel buttons, and assertive Alert live region.
        app.clean_state = CleanState::Confirm;
        let confirm = a11y_tree(|ui| app.dock(ui, &mut Clicks::default()));
        let del = find_a11y(&confirm, |n| {
            n.role() == a11y::Role::Button && n.label().is_some_and(|l| l.starts_with("Delete"))
        });
        assert!(!del.is_disabled());
        let cancel = find_a11y(&confirm, |n| {
            n.role() == a11y::Role::Button && n.label() == Some("Cancel")
        });
        assert!(!cancel.is_disabled());
        let alert = find_a11y(&confirm, |n| n.role() == a11y::Role::Alert);
        assert_eq!(alert.live(), Some(a11y::Live::Assertive));
        assert!(alert.is_live_atomic());
        assert!(
            alert.label().unwrap().contains("Can't be undone"),
            "{:?}",
            alert.label()
        );

        // After cleaning with a scan running: dock Scan again button is disabled with description.
        app.clean_state = CleanState::Idle;
        app.last_clean = Some(Cleaned {
            drive: 0,
            deleted: 50 << 20,
            ..Default::default()
        });
        app.scans_running = 1;
        let after = a11y_tree(|ui| app.dock(ui, &mut Clicks::default()));
        let scan_again = find_a11y(&after, |n| {
            n.role() == a11y::Role::Button && n.label() == Some("Scan again")
        });
        assert!(scan_again.is_disabled());
        assert_eq!(
            scan_again.description(),
            Some("Available once the scan that's running finishes.")
        );

        // Disabled Clean button when ticked item is not cleanable in this build exposes LATER_BUILD description.
        app.last_clean = None;
        app.scans_running = 0;
        app.findings[0].rule = None;
        let disabled = a11y_tree(|ui| app.dock(ui, &mut Clicks::default()));
        let btn = find_a11y(&disabled, |n| {
            n.role() == a11y::Role::Button && n.label().is_some_and(|l| l.starts_with("Free"))
        });
        assert!(btn.is_disabled());
        assert_eq!(btn.description(), Some(LATER_BUILD));
    }

    #[test]
    fn a11y_checkboxes_mixed_group_and_disclosure_rows() {
        let (mut app, tx) = bare_app(KnownDirs::default());
        tx.send(ScanEvent::Drives(vec![test_drive(Path::new(r"C:\"))]))
            .unwrap();
        app.drain_events();
        app.auto_done = true;

        let f1 = test_finding(
            "Thumbnails",
            "Rebuilt automatically.",
            Some("thumbnails"),
            200 << 20,
            r"C:\a",
        );
        let f2 = test_finding(
            "Shader cache",
            "Recompiled on next launch.",
            Some("dx_shader"),
            300 << 20,
            r"C:\b",
        );

        app.findings.extend([f1, f2]);
        app.checked.extend([true, false]);
        app.order[0].extend([0, 1]);
        app.outcome.extend([None, None]);
        app.open_row = Some(0);

        let tree = a11y_tree(|ui| app.group(ui, Group::CachesTemp, &mut Clicks::default(), false));

        let gbox = find_a11y(&tree, |n| {
            n.role() == a11y::Role::CheckBox
                && n.label().is_some_and(|l| l.contains("verified caches"))
        });
        assert_eq!(gbox.toggled(), Some(a11y::Toggled::Mixed));

        let cb1 = find_a11y(&tree, |n| {
            n.role() == a11y::Role::CheckBox && n.label() == Some("Select Thumbnails")
        });
        assert_eq!(cb1.toggled(), Some(a11y::Toggled::True));

        let cb2 = find_a11y(&tree, |n| {
            n.role() == a11y::Role::CheckBox && n.label() == Some("Select Shader cache")
        });
        assert_eq!(cb2.toggled(), Some(a11y::Toggled::False));

        let row1 = find_a11y(&tree, |n| {
            n.role() == a11y::Role::DisclosureTriangle
                && n.label().is_some_and(|l| l.starts_with("Thumbnails,"))
        });
        assert_eq!(row1.is_expanded(), Some(true));
        assert!(row1.label().unwrap().contains("Rebuilt automatically."));

        let row2 = find_a11y(&tree, |n| {
            n.role() == a11y::Role::DisclosureTriangle
                && n.label().is_some_and(|l| l.starts_with("Shader cache,"))
        });
        assert_eq!(row2.is_expanded(), Some(false));
        assert!(row2.label().unwrap().contains("Recompiled on next launch."));

        // Opened row's "Show in Explorer" link emits Role::Link, not Role::Label.
        let show = find_a11y(&tree, |n| n.label() == Some("Show in Explorer"));
        assert_eq!(show.role(), a11y::Role::Link);
        assert_eq!(show.value(), None);
    }

    #[test]
    fn a11y_drives_disclosures_apps_uninstall_retry_and_folders() {
        let (mut app, tx) = bare_app(KnownDirs::default());
        let mut d1 = test_drive(Path::new(r"C:\"));
        d1.recycle_bin = 10 << 20;
        let mut d2 = test_drive(Path::new(r"D:\"));
        d2.kind = DriveKind::Removable;
        tx.send(ScanEvent::Drives(vec![d1, d2])).unwrap();
        app.drain_events();
        app.drives[1].status = DriveStatus::NotScanned;
        app.auto_done = true;

        // Drive rows + Scan button in other_drives.
        let drives_tree = a11y_tree(|ui| app.other_drives(ui, &mut Clicks::default()));
        let d_row = find_a11y(&drives_tree, |n| {
            n.role() == a11y::Role::Button && n.label().is_some_and(|l| l.starts_with("D:"))
        });
        assert_eq!(d_row.toggled(), Some(a11y::Toggled::False));
        let d_scan = find_a11y(&drives_tree, |n| {
            n.role() == a11y::Role::Button && n.label() == Some("Scan D:")
        });
        assert!(!d_scan.is_disabled());

        // Drive chips in narrow_strip.
        let strip_tree = a11y_tree(|ui| app.narrow_strip(ui, &mut Clicks::default()));
        let c_chip = find_a11y(&strip_tree, |n| {
            n.role() == a11y::Role::Button && n.label().is_some_and(|l| l.starts_with("C:"))
        });
        assert_eq!(c_chip.toggled(), Some(a11y::Toggled::True));
        let d_chip = find_a11y(&strip_tree, |n| {
            n.role() == a11y::Role::Button && n.label().is_some_and(|l| l.starts_with("D:"))
        });
        assert_eq!(d_chip.toggled(), Some(a11y::Toggled::False));
        let details_link = find_a11y(&strip_tree, |n| n.label() == Some("Drive details"));
        assert_eq!(details_link.role(), a11y::Role::Link);

        // Managed block disclosure + action button.
        app.managed_open = true;
        let managed = app.managed();
        let managed_tree = a11y_tree(|ui| app.managed_block(ui, &managed, &mut Clicks::default()));
        let m_hdr = find_a11y(&managed_tree, |n| {
            n.role() == a11y::Role::DisclosureTriangle
                && n.label()
                    .is_some_and(|l| l.starts_with("Windows-managed storage"))
        });
        assert_eq!(m_hdr.is_expanded(), Some(true));
        let m_act = find_a11y(&managed_tree, |n| {
            n.role() == a11y::Role::Button && n.label().is_some_and(|l| l.contains("Recycle Bin"))
        });
        assert!(!m_act.is_disabled());

        // Grew block disclosure.
        let change = history::Change {
            key: "folder:downloads".into(),
            label: "Downloads".into(),
            drive: 0,
            then: 1 << 30,
            now: 2 << 30,
            since: 1_700_000_000,
            cleaned_from: None,
        };
        let grew_tree = a11y_tree(|ui| app.grew_block(ui, &[&change], &mut Clicks::default()));
        let g_hdr = find_a11y(&grew_tree, |n| {
            n.role() == a11y::Role::DisclosureTriangle
                && n.label().is_some_and(|l| l.starts_with("What grew"))
        });
        assert_eq!(g_hdr.is_expanded(), Some(false));

        // Apps block disclosure, sort toggle buttons, Uninstall button, and uninstall_panel live status + buttons.
        let demo_app = InstalledApp {
            name: "DemoApp".into(),
            publisher: "Acme".into(),
            location: None,
            source: AppSource::Programs,
            removable: true,
            entry: None,
        };
        app.apps_loaded = true;
        app.apps_open = true;
        app.apps_view = vec![AppRow::new(
            demo_app.clone(),
            Some((120 << 20, false)),
            &app.dirs,
            &app.drives,
        )];
        app.uninstall = Some(UninstallJob {
            app: demo_app,
            stage: Stage::Ask,
        });
        let apps_tree = a11y_tree(|ui| app.apps_block(ui, &mut Clicks::default()));
        let a_hdr = find_a11y(&apps_tree, |n| {
            n.role() == a11y::Role::DisclosureTriangle
                && n.label().is_some_and(|l| l.starts_with("Installed apps"))
        });
        assert_eq!(a_hdr.is_expanded(), Some(true));
        let sort_largest = find_a11y(&apps_tree, |n| {
            n.role() == a11y::Role::Button && n.label() == Some("Largest")
        });
        assert_eq!(sort_largest.toggled(), Some(a11y::Toggled::True));
        let u_status = find_a11y(&apps_tree, |n| {
            n.role() == a11y::Role::Status && n.label().is_some_and(|l| l.contains("DemoApp"))
        });
        assert_eq!(u_status.live(), Some(a11y::Live::Polite));
        assert!(u_status.is_live_atomic());
        let u_btn = find_a11y(&apps_tree, |n| {
            n.role() == a11y::Role::Button && n.label() == Some("Uninstall DemoApp")
        });
        assert!(!u_btn.is_disabled());

        // Retry block live status + link.
        app.retry_note = Some("Measured 2 folders as administrator.".into());
        let retry_tree = a11y_tree(|ui| app.retry_block(ui, &mut Clicks::default()));
        let r_status = find_a11y(&retry_tree, |n| {
            n.role() == a11y::Role::Status
                && n.label() == Some("Measured 2 folders as administrator.")
        });
        assert_eq!(r_status.live(), Some(a11y::Live::Polite));
        assert!(r_status.is_live_atomic());

        // Expandable folder_row disclosure.
        let folder_tree = a11y_tree(|ui| {
            folder_row(
                ui,
                FolderRow {
                    name: "Users",
                    bytes: 40 << 30,
                    partial: false,
                    can_open: true,
                    open: true,
                    openness: 1.0,
                    depth: 0,
                },
            );
        });
        let f_row = find_a11y(&folder_tree, |n| {
            n.role() == a11y::Role::DisclosureTriangle
                && n.label().is_some_and(|l| l.starts_with("Users,"))
        });
        assert_eq!(f_row.is_expanded(), Some(true));
    }

    #[test]
    fn a11y_static_text_receipts_group_headers_and_data_rows() {
        // 1. Pre-clean receipt lines.
        let mut f = test_finding(
            "Thumbnails",
            "Rebuilt automatically.",
            Some("thumbnails"),
            300 << 20,
            r"C:\a",
        );
        f.action = Action::DeleteNow;
        let pre_tree =
            a11y_tree(|ui| receipt(ui, &f, 200 << 20, 100 << 20, false, &mut Clicks::default()));
        for (k, v) in [
            ("Deleted for good", amount(200 << 20)),
            ("To the Recycle Bin", amount(0)),
            ("Kept", amount(100 << 20)),
            ("Total", amount(300 << 20)),
        ] {
            let expected = format!("{k}: {v}");
            let n = find_a11y(&pre_tree, |n| {
                n.role() == a11y::Role::Label && n.label() == Some(expected.as_str())
            });
            assert_eq!(n.value(), None);
        }

        // 2. Post-clean what_happened receipt lines.
        let mut post = Receipt {
            measured: 350 << 20,
            free_before: Some(100 << 30),
            free_after: Some((100 << 30) + (200 << 20)),
            ..Default::default()
        };
        post.deleted.add("a.db".into(), 100 << 20);
        post.deleted.add("b.db".into(), 100 << 20);
        post.recycled.add("b.tmp".into(), 50 << 20);
        post.kept.add("k.dat".into(), 60 << 20);
        post.in_use.add("lock.db".into(), 25 << 20);
        post.denied.add("sys.db".into(), 15 << 20);
        let post_outcome = Ok(post);
        let post_tree = a11y_tree(|ui| {
            what_happened(
                ui,
                0,
                &post_outcome,
                "C:",
                true,
                true,
                &mut Clicks::default(),
            )
        });
        for expected in [
            format!("Deleted · 2 files: {}", amount(200 << 20)),
            format!("Recycled · 1 file: {}", amount(50 << 20)),
            format!("Kept: {}", amount(60 << 20)),
            format!("Left, in use · 1: {}", amount(25 << 20)),
            format!("Left, Windows refused · 1: {}", amount(15 << 20)),
            format!("The scan measured: {}", amount(350 << 20)),
            format!("C: free space: +{}", amount(200 << 20)),
        ] {
            let n = find_a11y(&post_tree, |n| {
                n.role() == a11y::Role::Label && n.label() == Some(expected.as_str())
            });
            assert_eq!(n.value(), None);
        }

        // 3. Group headers (CachesTemp with items + sibling checkbox, Leftovers with items, Leftovers empty + note_row).
        let (mut app, tx) = bare_app(KnownDirs::default());
        let mut d1 = test_drive(Path::new(r"C:\"));
        d1.recycle_bin = 10 << 20;
        tx.send(ScanEvent::Drives(vec![d1])).unwrap();
        app.drain_events();
        app.auto_done = true;
        app.apps_loaded = true;

        let f_cache = test_finding(
            "Thumbnails",
            "Rebuilt automatically.",
            Some("thumbnails"),
            200 << 20,
            r"C:\a",
        );
        let mut f_left = test_finding(
            "OldAppData",
            "No installed app matched.",
            None,
            150 << 20,
            r"C:\left",
        );
        f_left.group = Group::Leftovers;
        app.findings.extend([f_cache, f_left]);
        app.checked.extend([true, false]);
        app.order[Group::CachesTemp as usize].push(0);
        app.order[Group::Leftovers as usize].push(1);
        app.outcome.extend([None, None]);

        let cache_tree =
            a11y_tree(|ui| app.group(ui, Group::CachesTemp, &mut Clicks::default(), false));
        let cache_hdr = find_a11y(&cache_tree, |n| n.role() == a11y::Role::Heading);
        let cache_hdr_lbl = cache_hdr.label().unwrap();
        assert!(
            cache_hdr_lbl.contains("Caches & temporary files"),
            "{cache_hdr_lbl}"
        );
        assert!(
            cache_hdr_lbl.contains("Verified caches are selected."),
            "{cache_hdr_lbl}"
        );
        assert!(
            cache_hdr_lbl.contains(&amount(200 << 20)),
            "{cache_hdr_lbl}"
        );
        assert_eq!(cache_hdr.value(), None);
        // Group checkbox remains an independent sibling node.
        let gbox = find_a11y(&cache_tree, |n| {
            n.role() == a11y::Role::CheckBox
                && n.label().is_some_and(|l| l.contains("verified caches"))
        });
        assert_eq!(gbox.toggled(), Some(a11y::Toggled::True));

        let left_tree =
            a11y_tree(|ui| app.group(ui, Group::Leftovers, &mut Clicks::default(), false));
        let left_hdr = find_a11y(&left_tree, |n| n.role() == a11y::Role::Heading);
        let left_hdr_lbl = left_hdr.label().unwrap();
        assert!(left_hdr_lbl.contains("App leftovers"), "{left_hdr_lbl}");
        assert!(
            left_hdr_lbl.contains("Review before recycling. These start unchecked."),
            "{left_hdr_lbl}"
        );
        assert!(left_hdr_lbl.contains(&amount(150 << 20)), "{left_hdr_lbl}");

        // Empty group emits heading without total and note_row with Role::Label (scanning and done states).
        app.order[Group::Leftovers as usize].clear();
        let scanning_tree =
            a11y_tree(|ui| app.group(ui, Group::Leftovers, &mut Clicks::default(), false));
        let scanning_hdr = find_a11y(&scanning_tree, |n| n.role() == a11y::Role::Heading);
        assert_eq!(
            scanning_hdr.label(),
            Some("App leftovers, Review before recycling. These start unchecked.")
        );
        let scan_note = find_a11y(&scanning_tree, |n| {
            n.role() == a11y::Role::Label && n.label() == Some("Scanning C:…")
        });
        assert_eq!(scan_note.value(), None);

        app.drives[0].status = DriveStatus::Done(0.0);
        let empty_tree =
            a11y_tree(|ui| app.group(ui, Group::Leftovers, &mut Clicks::default(), false));
        let empty_hdr = find_a11y(&empty_tree, |n| n.role() == a11y::Role::Heading);
        assert_eq!(
            empty_hdr.label(),
            Some("App leftovers, Review before recycling. These start unchecked.")
        );
        let note = find_a11y(&empty_tree, |n| {
            n.role() == a11y::Role::Label && n.label() == Some("Nothing found here.")
        });
        assert_eq!(note.value(), None);

        // 4. grew_block rows when expanded.
        app.history.open = true;
        let change = history::Change {
            key: "folder:downloads".into(),
            label: "Downloads".into(),
            drive: 0,
            then: 1 << 30,
            now: 2 << 30,
            since: 1_700_000_000,
            cleaned_from: None,
        };
        let grew_tree = a11y_tree(|ui| app.grew_block(ui, &[&change], &mut Clicks::default()));
        let grew_row = find_a11y(&grew_tree, |n| {
            n.role() == a11y::Role::Label && n.label().is_some_and(|l| l.starts_with("Downloads,"))
        });
        let grew_lbl = grew_row.label().unwrap();
        assert!(grew_lbl.contains(&amount(1 << 30)), "{grew_lbl}");
        assert!(grew_lbl.contains(&amount(2 << 30)), "{grew_lbl}");
        assert!(
            grew_lbl.contains(&format!("+{}", amount(1 << 30))),
            "{grew_lbl}"
        );
        assert_eq!(grew_row.value(), None);

        // 5. managed_block rows when expanded.
        app.managed_open = true;
        let managed = app.managed();
        let managed_tree = a11y_tree(|ui| app.managed_block(ui, &managed, &mut Clicks::default()));
        let bin_row = find_a11y(&managed_tree, |n| {
            n.role() == a11y::Role::Label
                && n.label().is_some_and(|l| l.starts_with("Recycle Bin,"))
        });
        let bin_lbl = bin_row.label().unwrap();
        assert!(bin_lbl.contains(&amount(10 << 20)), "{bin_lbl}");
        assert_eq!(bin_row.value(), None);
        // Existing action control stays a separate sibling node.
        let bin_act = find_a11y(&managed_tree, |n| {
            n.role() == a11y::Role::Button && n.label().is_some_and(|l| l.contains("Recycle Bin"))
        });
        assert!(!bin_act.is_disabled());

        // 6. app_row: non-elided normal app, empty publisher app, and uninstalled app.
        let mk_app = |name: &str, publisher: &str| InstalledApp {
            name: name.into(),
            publisher: publisher.into(),
            location: None,
            source: AppSource::Programs,
            removable: true,
            entry: None,
        };
        app.apps_open = true;
        let mut old_row = AppRow::new(mk_app("OldApp", "Legacy"), None, &app.dirs, &app.drives);
        old_row.gone = true;
        app.apps_view = vec![
            AppRow::new(
                mk_app("DemoApp", "Acme"),
                Some((120 << 20, false)),
                &app.dirs,
                &app.drives,
            ),
            AppRow::new(
                mk_app("SoloApp", ""),
                Some((80 << 20, false)),
                &app.dirs,
                &app.drives,
            ),
            old_row,
        ];
        let apps_tree = a11y_tree(|ui| app.apps_block(ui, &mut Clicks::default()));
        let demo_expected = format!("DemoApp, Acme, {}", amount(120 << 20));
        let demo_node = find_a11y(&apps_tree, |n| {
            n.role() == a11y::Role::Label && n.label() == Some(demo_expected.as_str())
        });
        assert_eq!(demo_node.value(), None);
        let solo_expected = format!("SoloApp, {}", amount(80 << 20));
        let solo_node = find_a11y(&apps_tree, |n| {
            n.role() == a11y::Role::Label && n.label() == Some(solo_expected.as_str())
        });
        assert_eq!(solo_node.value(), None);
        let gone_node = find_a11y(&apps_tree, |n| {
            n.role() == a11y::Role::Label && n.label() == Some("OldApp, Uninstalled")
        });
        assert_eq!(gone_node.value(), None);

        // 7. Non-expandable folder_row emits Role::Label without DisclosureTriangle; expandable emits only DisclosureTriangle.
        let leaf_tree = a11y_tree(|ui| {
            folder_row(
                ui,
                FolderRow {
                    name: "Files and small folders",
                    bytes: 500 << 20,
                    partial: false,
                    can_open: false,
                    open: false,
                    openness: 0.0,
                    depth: 2,
                },
            );
            folder_row(
                ui,
                FolderRow {
                    name: "System Volume Information",
                    bytes: 4 << 30,
                    partial: true,
                    can_open: false,
                    open: false,
                    openness: 0.0,
                    depth: 0,
                },
            );
        });
        let leaf_expected = format!("Files and small folders, {}", amount(500 << 20));
        let leaf_node = find_a11y(&leaf_tree, |n| {
            n.role() == a11y::Role::Label && n.label() == Some(leaf_expected.as_str())
        });
        assert_eq!(leaf_node.value(), None);
        let partial_expected = format!("System Volume Information, ≥\u{a0}{}", amount(4 << 30));
        let partial_node = find_a11y(&leaf_tree, |n| {
            n.role() == a11y::Role::Label && n.label() == Some(partial_expected.as_str())
        });
        assert_eq!(partial_node.value(), None);
        assert!(
            !leaf_tree
                .nodes
                .iter()
                .any(|(_, n)| n.role() == a11y::Role::DisclosureTriangle),
            "non-expandable folder_row must not emit DisclosureTriangle"
        );

        let exp_tree = a11y_tree(|ui| {
            folder_row(
                ui,
                FolderRow {
                    name: "Users",
                    bytes: 40 << 30,
                    partial: false,
                    can_open: true,
                    open: false,
                    openness: 0.0,
                    depth: 0,
                },
            );
        });
        let exp_expected = format!("Users, {}", amount(40 << 30));
        assert_eq!(
            exp_tree
                .nodes
                .iter()
                .filter(|(_, n)| n.label() == Some(exp_expected.as_str()))
                .count(),
            1,
            "expandable folder_row must not duplicate spoken text"
        );

        // 8. Standalone note_row emits Role::Label.
        let note_tree = a11y_tree(|ui| note_row(ui, "Scan D: to check this drive."));
        let note_node = find_a11y(&note_tree, |n| {
            n.role() == a11y::Role::Label && n.label() == Some("Scan D: to check this drive.")
        });
        assert_eq!(note_node.value(), None);
    }

    #[test]
    fn stopping_a_scan_marks_drives_stopped_skips_history_and_allows_rescan() {
        let (base, mut dirs, ex) = setup("ui-stop-scan");
        dirs.userprofile = Some(base.join("me"));
        let mopper = dirs.local_appdata.clone().unwrap().join("Mopper");
        let (events_tx, events) = std::sync::mpsc::channel();
        let (commands, commands_rx) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let scan = Scan {
            events,
            commands,
            cancel: cancel.clone(),
            shutdown: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Progress::default()),
        };
        let mut app = MopperApp::with(scan, dirs);
        events_tx
            .send(ScanEvent::Drives(vec![test_drive(&base)]))
            .unwrap();
        events_tx
            .send(ScanEvent::Finding(Box::new(
                crate::clean::tests::finding_for(vec![ex.clone()], "thumbnails"),
            )))
            .unwrap();
        app.drain_events();

        // While scanning: header shows Stop, Scan again is blocked with a clear reason.
        let header_scanning = painted(|ui| app.header(ui, &mut Clicks::default()));
        assert!(
            header_scanning.iter().any(|t| t == "Stop"),
            "{header_scanning:?}"
        );
        assert!(!app.can_scan_again());
        assert_eq!(
            app.scan_again_blocker(),
            Some("Available once the scan that's running finishes.")
        );

        // Clicking Stop sets cancel, sends Command::Stop, and shows Stopping…
        app.apply(Clicks {
            stop_scan: true,
            ..Default::default()
        });
        assert!(app.stopping_scan);
        assert!(cancel.load(Ordering::Relaxed));
        assert!(matches!(commands_rx.try_recv(), Ok(Command::Stop)));
        let header_stopping = painted(|ui| app.header(ui, &mut Clicks::default()));
        assert!(
            header_stopping.iter().any(|t| t == "Stopping"),
            "{header_stopping:?}"
        );

        // Scanner emits ScanEvent::Stopped: drive becomes Stopped, history is not written, Scan again is enabled.
        events_tx.send(ScanEvent::Stopped).unwrap();
        app.drain_events();
        assert_eq!(app.scans_running, 0);
        assert!(app.scan_stopped);
        assert!(!app.stopping_scan);
        assert!(matches!(app.drives[0].status, DriveStatus::Stopped));
        assert!(app.can_scan_again());
        let header_stopped = painted(|ui| app.header(ui, &mut Clicks::default()));
        assert!(
            header_stopped.iter().any(|t| t.ends_with(" · stopped")),
            "{header_stopped:?}"
        );
        assert!(
            header_stopped.iter().any(|t| t == "Scan again"),
            "{header_stopped:?}"
        );

        // Opt-in history must never record a stopped/incomplete scan.
        app.history.state = history::Loaded::On(history::History::new(1_765_000_000));
        app.remember();
        assert!(!app.history.recorded_once && app.history.kept_keys.is_empty());
        assert!(!mopper.exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stopping_a_cleanup_batch_cancels_between_findings_and_leaves_remaining_untouched() {
        let (base, dirs, ex) = setup("ui-stop-clean");
        let f0_dir = ex.clone();
        fs_write(&f0_dir.join("thumbcache_16.db"), 100);
        let f1_dir = dirs.local_appdata.clone().unwrap().join("Temp");
        std::fs::create_dir_all(&f1_dir).unwrap();
        let f1_file = f1_dir.join("old.tmp");
        fs_write(&f1_file, 200);

        let f0 = scanned(vec![f0_dir.clone()]);
        let mut f1 = crate::clean::tests::finding_for(vec![f1_dir.clone()], "thumbnails");
        f1.bytes = 200;
        f1.files = 1;

        let (mut app, _tx) = bare_app(dirs);
        app.drives.push(DriveState {
            info: test_drive(&base),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(0.0),
            denied: vec![],
        });
        for (idx, f) in [f0, f1].into_iter().enumerate() {
            app.order[f.group as usize].push(idx);
            app.checked.push(true);
            app.outcome.push(None);
            app.findings.push(f);
        }
        app.scans_running = 0;
        app.auto_done = true;

        // Test dock Stop -> Stopping transition using a gated running state.
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let cancel_clone = cancel_flag.clone();
        app.clean_state = CleanState::Running {
            handle: Some(std::thread::spawn(move || {
                let _ = rx.recv();
                let mut r = Receipt::stopped_partway(100, clean::Log::default());
                r.problems.push(
                    "You stopped cleaning. Above is what Mopper logged before it stopped.".into(),
                );
                CleanResult {
                    outcomes: vec![(0, Ok(r))],
                    bin: None,
                    stopped: cancel_clone.load(Ordering::Relaxed),
                }
            })),
            logs: Vec::new(),
            cancel: cancel_flag.clone(),
            stopping: false,
        };

        let dock_running = painted(|ui| app.dock(ui, &mut Clicks::default()));
        assert!(dock_running.iter().any(|t| t == "Stop"), "{dock_running:?}");

        app.apply(Clicks {
            clean: Some(CleanClick::Stop),
            ..Default::default()
        });
        assert!(cancel_flag.load(Ordering::Relaxed));
        let dock_stopping = painted(|ui| app.dock(ui, &mut Clicks::default()));
        assert!(
            dock_stopping.iter().any(|t| t == "Stopping"),
            "{dock_stopping:?}"
        );

        let _ = tx.send(());
        let start = Instant::now();
        while !matches!(&app.clean_state, CleanState::Running { handle, .. } if handle.as_ref().is_some_and(|h| h.is_finished()))
        {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        app.finish_cleaning();

        // Finding 0 recorded a stopped partial receipt; finding 1 was never started and stays checked & intact on disk.
        assert!(app.last_clean.as_ref().is_some_and(|c| c.stopped));
        assert!(matches!(app.outcome[0], Some(Ok(ref r)) if r.stopped));
        assert!(
            app.outcome[1].is_none(),
            "unstarted finding must remain untouched"
        );
        assert!(app.checked[1], "unstarted finding stays checked");
        assert!(f1_file.exists(), "unstarted finding's files remain on disk");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn streaming_retry_shows_live_progress_and_applies_partial_results_on_cancel() {
        use std::sync::Mutex;
        static GATE: Mutex<Option<std::sync::mpsc::Receiver<()>>> = Mutex::new(None);
        static SENT_ONE: AtomicBool = AtomicBool::new(false);

        fn fake_streaming_cancel(
            jobs: &[elevated::Job],
            cancel: &elevated::RetryCancel,
            on_one: &mut dyn FnMut(usize, elevated::Measured),
        ) -> Result<usize, elevated::Failure> {
            // Measure Recovery (index 1) first or index 0 (System Volume Information -> refused) and index 1 (Recovery -> 12 GB).
            for (i, j) in jobs.iter().enumerate() {
                if cancel.is_cancelled() {
                    return Err(elevated::Failure::Cancelled);
                }
                if j.path.file_name().and_then(|n| n.to_str()) == Some("Recovery") {
                    on_one(i, measured(12 * GB, 40, 0));
                    SENT_ONE.store(true, Ordering::SeqCst);
                    if let Some(rx) = GATE.lock().unwrap().take() {
                        let _ = rx.recv();
                    }
                    if cancel.is_cancelled() {
                        return Err(elevated::Failure::Cancelled);
                    }
                }
            }
            Ok(jobs.len())
        }

        let (gate_tx, gate_rx) = std::sync::mpsc::channel();
        *GATE.lock().unwrap() = Some(gate_rx);
        SENT_ONE.store(false, Ordering::SeqCst);

        let (mut app, _root) = retry_app();
        app.retry_fn = fake_streaming_cancel;
        app.apply(Clicks {
            retry: true,
            ..Default::default()
        });

        let start = Instant::now();
        while !SENT_ONE.load(Ordering::SeqCst) {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        app.drain_retry();

        let during = painted(|ui| app.largest(ui, &app.drives[0], &mut Clicks::default()));
        assert!(
            during
                .iter()
                .any(|t| t == "Measuring as administrator · 1 of 4 folders…"),
            "{during:?}"
        );
        assert!(during.iter().any(|t| t == "Cancel"), "{during:?}");

        // Cancel mid-retry.
        app.apply(Clicks {
            retry_cancel: true,
            ..Default::default()
        });
        assert!(app
            .retry
            .as_ref()
            .is_some_and(|r| r.cancelling && r.cancel.is_cancelled()));
        let cancelling = painted(|ui| app.largest(ui, &app.drives[0], &mut Clicks::default()));
        assert!(
            cancelling.iter().any(|t| t == "Cancelling…"),
            "{cancelling:?}"
        );

        let _ = gate_tx.send(());
        finish(&mut app);

        // Recovery (12 GB) was applied, while unmeasured folders stay denied so user can retry them later.
        assert_eq!(
            app.drives[0]
                .tree
                .child("Recovery")
                .map(|c| (c.bytes, c.denied)),
            Some((12 * GB, false))
        );
        assert_eq!(
            app.drives[0]
                .tree
                .child("System Volume Information")
                .map(|c| c.denied),
            Some(true)
        );
        assert!(
            app.can_retry(),
            "unmeasured folders remain retryable after cancel"
        );
        let note = app.retry_note.as_deref().map(sp).unwrap_or_default();
        assert!(
            note.contains("Cancelled measuring as administrator") && note.contains("12.0 GB"),
            "{note:?}"
        );

        // TimedOut failure note is also clear and non-destructive.
        fn fake_timed_out(
            _: &[elevated::Job],
            _: &elevated::RetryCancel,
            _: &mut dyn FnMut(usize, elevated::Measured),
        ) -> Result<usize, elevated::Failure> {
            Err(elevated::Failure::TimedOut)
        }
        app.retry_fn = fake_timed_out;
        app.apply(Clicks {
            retry: true,
            ..Default::default()
        });
        finish(&mut app);
        let timeout_note = app.retry_note.as_deref().unwrap_or_default();
        assert!(timeout_note.contains("timed out"), "{timeout_note:?}");
    }

    #[test]
    fn lockout_explanations_match_active_operations() {
        let mut app = showcase();
        assert_eq!(app.scan_again_blocker(), None);
        assert_eq!(app.clean_blocker(), None);

        // Scan running
        app.scans_running = 1;
        assert_eq!(
            app.scan_again_blocker(),
            Some("Available once the scan that's running finishes.")
        );
        assert_eq!(app.clean_blocker(), None);
        app.scans_running = 0;

        // Cleaning confirming
        app.clean_state = CleanState::Confirm;
        assert_eq!(
            app.scan_again_blocker(),
            Some("Cancel or confirm the pending cleanup first.")
        );
        app.clean_state = CleanState::Idle;

        // Retry as administrator active
        let (_tx, rx) = std::sync::mpsc::channel();
        app.retry = Some(RetryState {
            handle: Some(std::thread::spawn(|| Ok(0))),
            rx,
            jobs: Vec::new(),
            results: vec![None; 3],
            done: 1,
            cancel: elevated::RetryCancel::new(),
            cancelling: false,
        });
        assert_eq!(
            app.scan_again_blocker(),
            Some("Available once measuring as administrator finishes.")
        );
        assert_eq!(
            app.clean_blocker(),
            Some("Available once measuring as administrator finishes.")
        );

        // Uninstall Found panel shows inline lockout note while retry is active.
        let mut u = uninstall_showcase(Stage::Found {
            rows: vec![5],
            shared: vec![],
            elsewhere: None,
            stopped: false,
        });
        let (_tx2, rx2) = std::sync::mpsc::channel();
        u.retry = Some(RetryState {
            handle: Some(std::thread::spawn(|| Ok(0))),
            rx: rx2,
            jobs: Vec::new(),
            results: vec![None; 3],
            done: 1,
            cancel: elevated::RetryCancel::new(),
            cancelling: false,
        });
        let panel = painted(|ui| u.apps_block(ui, &mut Clicks::default()));
        assert!(
            panel
                .iter()
                .any(|t| t == "Available once measuring as administrator finishes."),
            "{panel:?}"
        );
        app.retry = None;

        // Uninstall waiting
        app.uninstall = Some(UninstallJob {
            app: InstalledApp {
                name: "Zzq".into(),
                removable: true,
                ..Default::default()
            },
            stage: Stage::Waiting {
                checked: Instant::now(),
                gone: None,
                process: None,
                started: Instant::now(),
                exited: None,
            },
        });
        assert_eq!(
            app.scan_again_blocker(),
            Some("Available once the app being uninstalled is done.")
        );
        assert_eq!(
            app.clean_blocker(),
            Some("Available once the app being uninstalled is done.")
        );
    }

    #[test]
    fn folder_detail_renders_badge_full_consequence_and_evidence_read_only() {
        let root = PathBuf::from("/c");
        let dirs = KnownDirs {
            userprofile: Some(root.join("Users").join("a")),
            local_appdata: Some(root.join("Users").join("a").join("AppData").join("Local")),
            ..Default::default()
        };
        let (mut app, _tx) = bare_app(dirs);
        app.apps_loaded = true;
        let tree = DirNode {
            children: vec![DirNode {
                name: "Users".into(),
                bytes: 2 << 30,
                children: vec![DirNode {
                    name: "a".into(),
                    bytes: 2 << 30,
                    children: vec![DirNode {
                        name: "AppData".into(),
                        bytes: 2 << 30,
                        children: vec![DirNode {
                            name: "Local".into(),
                            bytes: 2 << 30,
                            children: vec![
                                DirNode {
                                    name: "D3DSCache".into(),
                                    bytes: 1 << 30,
                                    ..Default::default()
                                },
                                DirNode {
                                    name: "MysteryApp".into(),
                                    bytes: 500 << 20,
                                    ..Default::default()
                                },
                            ],
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let d = DriveState {
            info: test_drive(&root),
            tree,
            root_files: vec![],
            status: DriveStatus::Done(0.0),
            denied: vec![],
        };

        // 1. Rule-matched folder: shows badge, full multi-sentence consequence, evidence, Show in Explorer, and no cleanup actions.
        let path: Vec<String> = ["Users", "a", "AppData", "Local", "D3DSCache"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let text = painted(|ui| app.folder_detail(ui, &d, &path, &mut Clicks::default(), 1));
        assert!(
            text.iter().any(|s| s == "DirectX shader cache"),
            "missing badge: {text:?}"
        );
        assert!(
            text.iter()
                .any(|s| s.contains("Games and apps rebuild shaders")
                    && s.contains("Caches & temporary files")),
            "consequence was truncated or missing: {text:?}"
        );
        assert!(
            text.iter()
                .any(|s| s.contains("DirectX stores compiled shaders in D3DSCache")),
            "missing evidence: {text:?}"
        );
        assert!(
            text.iter().any(|s| s == "Show in Explorer"),
            "missing Show in Explorer: {text:?}"
        );
        assert!(
            !text
                .iter()
                .any(|s| s.contains("Delete") || s.contains("Recycle") || s.contains("Clean")),
            "inspector must be read-only: {text:?}"
        );

        // 2. Unrecognized folder: shows full consequence including portable app caveat without splitting on ". ".
        let path2: Vec<String> = ["Users", "a", "AppData", "Local", "MysteryApp"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let text2 = painted(|ui| app.folder_detail(ui, &d, &path2, &mut Clicks::default(), 1));
        assert!(
            text2.iter().any(|s| s == "Possibly left behind"),
            "missing badge: {text2:?}"
        );
        assert!(
            text2
                .iter()
                .any(|s| s.contains("portable app") && s.contains("command-line tool")),
            "portable app caveat was truncated: {text2:?}"
        );
        assert!(
            text2.iter().any(|s| s == "Show in Explorer"),
            "missing Show in Explorer: {text2:?}"
        );
    }

    #[test]
    fn unscanned_drive_shows_in_place_scan_prompt_and_transitions_through_scan() {
        let (events_tx, events) = std::sync::mpsc::channel();
        let (commands, commands_rx) = std::sync::mpsc::channel();
        let scan = Scan {
            events,
            commands,
            cancel: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Progress::default()),
        };
        let mut app = MopperApp::with(scan, KnownDirs::default());
        let mut usb = test_drive(std::path::Path::new(r"E:\"));
        usb.kind = DriveKind::Removable;
        usb.label = "USB".into();
        events_tx
            .send(ScanEvent::Drives(vec![
                test_drive(std::path::Path::new(r"C:\")),
                usb,
            ]))
            .unwrap();
        events_tx
            .send(ScanEvent::DriveDone {
                drive: 0,
                seconds: 1.0,
                files: 10,
                dirs: 2,
                bytes: 1024,
                unreadable: 0,
                denied: vec![],
            })
            .unwrap();
        events_tx.send(ScanEvent::Done).unwrap();
        app.drain_events();

        // Select the unscanned USB drive.
        app.apply(Clicks {
            drive: Some(1),
            ..Default::default()
        });
        assert_eq!(app.drive_sel, 1);
        assert_eq!(app.drives[1].status, DriveStatus::NotScanned);
        assert_eq!(app.status_parts(), vec!["E: not scanned"]);

        let left = painted(|ui| app.left_column(ui, &mut Clicks::default()));
        let narrow = painted(|ui| app.narrow_strip(ui, &mut Clicks::default()));
        let list_wide = painted(|ui| app.checklist(ui, &mut Clicks::default(), false));
        let list_narrow = painted(|ui| app.checklist(ui, &mut Clicks::default(), true));

        // Left column: no "so far", shows "Not scanned yet" and inline "Scan E:".
        assert!(left.iter().any(|t| t == "Largest on E:"), "{left:?}");
        assert!(!left.iter().any(|t| t.contains("so far")), "{left:?}");
        assert!(left.iter().any(|t| t == "Not scanned yet"), "{left:?}");
        assert!(left.iter().any(|t| t == "Scan E:"), "{left:?}");

        // Narrow strip: inline "Scan E:" without opening Drive details.
        assert!(narrow.iter().any(|t| t == "Scan E:"), "{narrow:?}");

        // Checklist (desktop and narrow): in-place prompt card + accurate group empty states.
        for list in [&list_wide, &list_narrow] {
            assert!(
                list.iter().any(|t| t == "E: hasn't been scanned yet"),
                "{list:?}"
            );
            assert!(list.iter().any(|t| t == "Scan E:"), "{list:?}");
            assert!(
                list.iter().any(|t| t == "Scan E: to check this drive."),
                "{list:?}"
            );
            assert!(!list.iter().any(|t| t == "Nothing found here."), "{list:?}");
        }

        // Click Scan E: -> transitions to Queued and dispatches Command::ScanDrive(1).
        app.apply(Clicks {
            scan_drive: Some(1),
            ..Default::default()
        });
        assert_eq!(app.drives[1].status, DriveStatus::Queued);
        assert!(matches!(commands_rx.try_recv(), Ok(Command::ScanDrive(1))));
        assert_eq!(app.status_parts(), vec!["Scanning E:…"]);

        let left_queued = painted(|ui| app.left_column(ui, &mut Clicks::default()));
        let list_queued = painted(|ui| app.checklist(ui, &mut Clicks::default(), false));
        assert!(
            left_queued.iter().any(|t| t == "Largest on E: · so far"),
            "{left_queued:?}"
        );
        assert!(
            left_queued.iter().any(|t| t == "Scanning…"),
            "{left_queued:?}"
        );
        assert!(
            list_queued.iter().any(|t| t == "Scanning E:…"),
            "{list_queued:?}"
        );
        assert!(
            !list_queued
                .iter()
                .any(|t| t == "E: hasn't been scanned yet"),
            "{list_queued:?}"
        );

        // Drive starts emitting root files -> Scanning.
        events_tx
            .send(ScanEvent::DriveRootFiles {
                drive: 1,
                files: vec![],
                bytes: 0,
            })
            .unwrap();
        app.drain_events();
        assert!(matches!(app.drives[1].status, DriveStatus::Scanning(_)));
        // Exercise both states independently of background disk traffic on the test host.
        app.pace_reason = || 0;
        let parts = app.status_parts();
        assert!(
            parts.len() == 1 && parts[0].starts_with("Scanning E:"),
            "{parts:?}"
        );
        app.pace_reason = || crate::pace::DISK;
        let paced = app.status_parts();
        assert_eq!(paced.len(), 2);
        assert!(paced[0].starts_with("Scanning E:"), "{paced:?}");
        assert_eq!(paced[1], "going slower while another app writes to disk");
        app.pace_reason = || 0;
        let list_scanning = painted(|ui| app.checklist(ui, &mut Clicks::default(), false));
        assert!(
            list_scanning.iter().any(|t| t == "Scanning E:…"),
            "{list_scanning:?}"
        );

        // Drive finishes empty -> Done.
        events_tx
            .send(ScanEvent::DriveDone {
                drive: 1,
                seconds: 2.0,
                files: 0,
                dirs: 1,
                bytes: 0,
                unreadable: 0,
                denied: vec![],
            })
            .unwrap();
        events_tx.send(ScanEvent::Done).unwrap();
        app.drain_events();
        assert!(matches!(app.drives[1].status, DriveStatus::Done(_)));

        let left_done = painted(|ui| app.left_column(ui, &mut Clicks::default()));
        let list_done = painted(|ui| app.checklist(ui, &mut Clicks::default(), false));
        assert!(
            left_done.iter().any(|t| t == "Largest on E: · file sizes"),
            "{left_done:?}"
        );
        assert!(
            list_done.iter().any(|t| t == "Nothing found here."),
            "{list_done:?}"
        );
    }

    #[test]
    fn failed_drive_shows_error_state_and_retries_cleanly() {
        let (events_tx, events) = std::sync::mpsc::channel();
        let (commands, commands_rx) = std::sync::mpsc::channel();
        let scan = Scan {
            events,
            commands,
            cancel: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Progress::default()),
        };
        let mut app = MopperApp::with(scan, KnownDirs::default());
        let mut usb = test_drive(std::path::Path::new(r"E:\"));
        usb.kind = DriveKind::Removable;
        events_tx
            .send(ScanEvent::Drives(vec![
                test_drive(std::path::Path::new(r"C:\")),
                usb,
            ]))
            .unwrap();
        events_tx.send(ScanEvent::Done).unwrap();
        app.drain_events();

        // Select and start scanning E:, then fail at the root.
        app.apply(Clicks {
            drive: Some(1),
            scan_drive: Some(1),
            ..Default::default()
        });
        assert!(matches!(commands_rx.try_recv(), Ok(Command::ScanDrive(1))));
        let reason = "The drive isn't connected or its root folder couldn't be found.";
        events_tx
            .send(ScanEvent::DriveFailed {
                drive: 1,
                reason: reason.into(),
            })
            .unwrap();
        events_tx.send(ScanEvent::Done).unwrap();
        app.drain_events();

        assert_eq!(app.drives[1].status, DriveStatus::Failed(reason.into()));
        assert_eq!(app.status_parts(), vec!["E: couldn't be read"]);

        let left = painted(|ui| app.left_column(ui, &mut Clicks::default()));
        let narrow = painted(|ui| app.narrow_strip(ui, &mut Clicks::default()));
        let list = painted(|ui| app.checklist(ui, &mut Clicks::default(), false));

        // Left column: no "so far", shows failure reason and "Try scanning again".
        assert!(left.iter().any(|t| t == "Largest on E:"), "{left:?}");
        assert!(!left.iter().any(|t| t.contains("so far")), "{left:?}");
        assert!(left.iter().any(|t| t == reason), "{left:?}");
        assert!(left.iter().any(|t| t == "Try scanning again"), "{left:?}");

        // Narrow strip: shows inline "Scan E:".
        assert!(narrow.iter().any(|t| t == "Scan E:"), "{narrow:?}");

        // Checklist: error card with reason + retry button, and group copy "Couldn't read E:.".
        assert!(list.iter().any(|t| t == "E: couldn't be read"), "{list:?}");
        assert!(list.iter().any(|t| t == reason), "{list:?}");
        assert!(list.iter().any(|t| t == "Try scanning again"), "{list:?}");
        assert!(list.iter().any(|t| t == "Couldn't read E:."), "{list:?}");
        assert!(!list.iter().any(|t| t == "Nothing found here."), "{list:?}");

        // Clicking Try scanning again re-dispatches Command::ScanDrive(1) and resets failure state.
        app.apply(Clicks {
            scan_drive: Some(1),
            ..Default::default()
        });
        assert!(matches!(commands_rx.try_recv(), Ok(Command::ScanDrive(1))));
        assert_eq!(app.drives[1].status, DriveStatus::Queued);
        assert_eq!(app.status_parts(), vec!["Scanning E:…"]);
    }

    #[test]
    fn min_target_rect_clamps_to_24px_within_bounds() {
        let bar = Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(400.0, 48.0));

        // Typical 13px link: wide enough, too short even after +4px padding (14 + 8 = 22 < 24).
        let wide_short = Rect::from_center_size(Pos2::new(200.0, 24.0), Vec2::new(60.0, 14.0));
        let hit = min_target_rect(wide_short, 4.0, bar);
        assert_eq!(hit.width(), 68.0);
        assert_eq!(hit.height(), MIN_TARGET);
        assert_eq!(hit.center(), wide_short.center());
        assert!(bar.contains_rect(hit));

        // Very small glyph rect: both dimensions clamp to 24.0.
        let tiny = Rect::from_center_size(Pos2::new(100.0, 24.0), Vec2::new(8.0, 10.0));
        let hit = min_target_rect(tiny, 4.0, bar);
        assert_eq!(hit.width(), MIN_TARGET);
        assert_eq!(hit.height(), MIN_TARGET);
        assert_eq!(hit.center(), tiny.center());
        assert!(bar.contains_rect(hit));

        // Near top-right corner of parent bar: shifts inward to stay within bounds while keeping >= 24x24.
        let corner = Rect::from_min_size(Pos2::new(392.0, 2.0), Vec2::new(6.0, 10.0));
        let hit = min_target_rect(corner, 4.0, bar);
        assert!(hit.width() >= MIN_TARGET);
        assert!(hit.height() >= MIN_TARGET);
        assert!(bar.contains_rect(hit));
    }

    #[test]
    fn link_color_allocates_at_least_24x24_and_shows_hover_affordance() {
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let samples: &[(&str, f32, Color32)] = &[
            ("X", 12.0, SHALLOWS),
            ("Show", 12.0, SHALLOWS),
            ("Keep it", 12.0, SHALLOWS),
            ("Include it", 12.0, SHALLOWS),
            ("Clear", 12.0, SHALLOWS),
            ("Close", 13.0, SHALLOWS),
            ("Retry as administrator", 13.0, SHALLOWS),
            ("Personal data kept · 12 MB · show", 13.0, FOAM),
        ];

        let mut rects = Vec::new();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            ..Default::default()
        };
        let mut out1 = ctx.run_ui(input, |ui| {
            for &(text, size, color) in samples {
                let r = link_color_response(ui, text, size, color);
                rects.push((text, r.rect));
            }
        });
        out1.textures_delta.clear();
        for &(text, rect) in &rects {
            assert!(
                rect.width() >= MIN_TARGET,
                "{text:?} width {} < {MIN_TARGET}",
                rect.width()
            );
            assert!(
                rect.height() >= MIN_TARGET,
                "{text:?} height {} < {MIN_TARGET}",
                rect.height()
            );
        }

        // Hover over the "Show" link's allocated hit box and verify cursor + visual affordance.
        let show_rect = rects.iter().find(|(t, _)| *t == "Show").unwrap().1;
        let hover_input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            events: vec![egui::Event::PointerMoved(show_rect.center())],
            ..Default::default()
        };
        let mut hovered = false;
        let mut out = ctx.run_ui(hover_input, |ui| {
            for &(text, size, color) in samples {
                let r = link_color_response(ui, text, size, color);
                if text == "Show" {
                    hovered = r.hovered();
                }
            }
        });
        out.textures_delta.clear();
        assert!(
            hovered,
            "Show link should report hovered when pointer is inside its 24x24 hit box"
        );
        assert_eq!(
            out.platform_output.cursor_icon,
            egui::CursorIcon::PointingHand
        );

        fn flatten(s: &egui::Shape, out: &mut Vec<egui::Shape>) {
            match s {
                egui::Shape::Vec(v) => v.iter().for_each(|c| flatten(c, out)),
                other => out.push(other.clone()),
            }
        }
        let mut shapes = Vec::new();
        out.shapes
            .iter()
            .for_each(|c| flatten(&c.shape, &mut shapes));
        assert!(
            shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r) if r.rect == show_rect && r.fill == SHALLOWS.gamma_multiply(0.10))),
            "hovered link should paint subtle highlight over full 24x24 hit box"
        );
        assert!(
            shapes.iter().any(
                |s| matches!(s, egui::Shape::LineSegment { stroke, .. } if stroke.color == SHALLOWS)
            ),
            "hovered link should paint underline in link color"
        );
    }

    #[test]
    fn keyboard_tab_shift_tab_space_enter_navigate_in_reading_order() {
        let root_c = PathBuf::from(r"C:\");
        let root_d = PathBuf::from(r"D:\");
        let (mut app, _tx) = bare_app(KnownDirs::default());
        app.drives.push(DriveState {
            info: test_drive(&root_c),
            tree: DirNode::default(),
            root_files: vec![("hiberfil.sys".into(), 4 * 1024 * 1024 * 1024)],
            status: DriveStatus::Done(1.0),
            denied: vec![],
        });
        let mut drive_d = test_drive(&root_d);
        drive_d.label = "Data".into();
        app.drives.push(DriveState {
            info: drive_d,
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::NotScanned,
            denied: vec![],
        });
        let f0 = sample_cache_finding("DirectX shader cache", 2 * 1024 * 1024 * 1024, &root_c);
        app.order[Group::CachesTemp as usize].push(0);
        app.checked.push(true);
        app.outcome.push(None);
        app.findings.push(f0);
        app.scans_running = 0;
        app.auto_done = true;

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        setup_style(&ctx);

        // Initial frame so egui knows all focusable widgets.
        let _ = step(&ctx, frame_input(), &mut app);

        // Walk Tab through the whole window and collect focused node labels + roles.
        let mut visited: Vec<(egui::accesskit::Role, String)> = Vec::new();
        for _ in 0..20 {
            let out = step(
                &ctx,
                key_input(egui::Key::Tab, egui::Modifiers::NONE),
                &mut app,
            );
            let focused_id = ctx.memory(|m| m.focused());
            if let (Some(fid), Some(update)) =
                (focused_id, out.platform_output.accesskit_update.as_ref())
            {
                let ak_id = fid.accesskit_id();
                if let Some((_, node)) = update.nodes.iter().find(|(id, _)| *id == ak_id) {
                    let entry = (node.role(), sp(node.label().unwrap_or("")));
                    if visited.first() == Some(&entry) {
                        break;
                    }
                    assert!(
                        has_shallows_focus_ring(&out.shapes),
                        "focused control {:?} should render a 2 px Shallows focus ring",
                        entry
                    );
                    visited.push(entry);
                }
            }
        }

        let pos = |role: egui::accesskit::Role, needle: &str| {
            visited
                .iter()
                .position(|(r, l)| *r == role && l.contains(needle))
                .unwrap_or_else(|| {
                    panic!("expected ({role:?}, *{needle}*) in visited: {visited:?}")
                })
        };

        let i_header = pos(egui::accesskit::Role::Button, "Scan again");
        let i_drive = pos(egui::accesskit::Role::Button, "D: Data");
        let i_scan_d = pos(egui::accesskit::Role::Button, "Scan D:");
        let i_managed = pos(
            egui::accesskit::Role::DisclosureTriangle,
            "Windows-managed storage",
        );
        let i_gbox = pos(
            egui::accesskit::Role::CheckBox,
            "verified caches & temporary files",
        );
        let i_fbox = pos(egui::accesskit::Role::CheckBox, "DirectX shader cache");
        let i_frow = pos(
            egui::accesskit::Role::DisclosureTriangle,
            "DirectX shader cache",
        );
        let i_dock = pos(egui::accesskit::Role::Button, "Clean ");

        assert!(
            i_header < i_drive
                && i_drive < i_scan_d
                && i_scan_d < i_managed
                && i_managed < i_gbox
                && i_gbox < i_fbox
                && i_fbox < i_frow
                && i_frow < i_dock,
            "Tab order should match visual reading order: {visited:?}"
        );

        // Shift+Tab moves backward from the dock button.
        ctx.memory_mut(|m| m.request_focus(dock_clean_id()));
        let _ = step(&ctx, frame_input(), &mut app);
        let _ = step(
            &ctx,
            key_input(egui::Key::Tab, egui::Modifiers::SHIFT),
            &mut app,
        );
        let _ = step(&ctx, frame_input(), &mut app);
        assert!(
            !ctx.memory(|m| m.has_focus(dock_clean_id())),
            "Shift+Tab should move focus away from dock button"
        );

        // Tab to the finding checkbox and toggle with Space.
        loop {
            let out = step(
                &ctx,
                key_input(egui::Key::Tab, egui::Modifiers::NONE),
                &mut app,
            );
            if let (Some(fid), Some(update)) = (
                ctx.memory(|m| m.focused()),
                out.platform_output.accesskit_update.as_ref(),
            ) {
                if update.nodes.iter().any(|(id, n)| {
                    *id == fid.accesskit_id()
                        && n.role() == egui::accesskit::Role::CheckBox
                        && n.label()
                            .is_some_and(|l| l.contains("DirectX shader cache"))
                }) {
                    break;
                }
            }
        }
        let _ = step(
            &ctx,
            key_input(egui::Key::Space, egui::Modifiers::NONE),
            &mut app,
        );
        assert!(
            !app.checked[0],
            "Space on focused finding checkbox should uncheck it"
        );
        let _ = step(
            &ctx,
            key_input(egui::Key::Space, egui::Modifiers::NONE),
            &mut app,
        );
        assert!(app.checked[0], "Space again should re-check it");

        // Next Tab lands on the finding row; Enter opens it in place.
        let _ = step(
            &ctx,
            key_input(egui::Key::Tab, egui::Modifiers::NONE),
            &mut app,
        );
        let _ = step(
            &ctx,
            key_input(egui::Key::Enter, egui::Modifiers::NONE),
            &mut app,
        );
        assert_eq!(
            app.open_row,
            Some(0),
            "Enter on focused finding row should open it in place"
        );

        // Focus the dock clean button and press Enter to enter CleanState::Confirm.
        ctx.memory_mut(|m| m.request_focus(dock_clean_id()));
        let _ = step(&ctx, frame_input(), &mut app);
        let _ = step(
            &ctx,
            key_input(egui::Key::Enter, egui::Modifiers::NONE),
            &mut app,
        );
        assert!(
            matches!(app.clean_state, CleanState::Confirm),
            "Enter on focused dock clean button should open confirmation"
        );
    }

    #[test]
    fn header_focus_order_is_left_to_right_during_clipped_scan() {
        let root_c = PathBuf::from(r"C:\");
        let (mut app, _tx) = bare_app(KnownDirs::default());
        app.drives.push(DriveState {
            info: test_drive(&root_c),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Scanning(Instant::now()),
            denied: vec![],
        });
        app.scans_running = 1;
        // Add a second status clause so the header status clips at 700 px while Stop still fits.
        app.pace_reason = || crate::pace::DISK;

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        setup_style(&ctx);

        let run_header = |width: f32, input: egui::RawInput, app: &MopperApp| {
            let mut input = input;
            input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 48.0)));
            let mut out = ctx.run_ui(input, |ui| {
                egui::Panel::top("hdr")
                    .exact_size(48.0)
                    .frame(
                        Frame::new()
                            .fill(ABYSS)
                            .inner_margin(Margin::symmetric(16, 0)),
                    )
                    .show(ui, |ui| app.header(ui, &mut Clicks::default()));
            });
            out.textures_delta.clear();
            out
        };

        // Initial frame to register focusable header widgets.
        let _ = run_header(700.0, frame_input(), &app);

        let mut visited: Vec<(egui::accesskit::Role, String)> = Vec::new();
        for _ in 0..8 {
            let out = run_header(
                700.0,
                key_input(egui::Key::Tab, egui::Modifiers::NONE),
                &app,
            );
            let focused_id = ctx.memory(|m| m.focused());
            if let (Some(fid), Some(update)) =
                (focused_id, out.platform_output.accesskit_update.as_ref())
            {
                let ak_id = fid.accesskit_id();
                if let Some((_, node)) = update.nodes.iter().find(|(id, _)| *id == ak_id) {
                    let entry = (node.role(), sp(node.label().unwrap_or("")));
                    if visited.first() == Some(&entry) {
                        break;
                    }
                    visited.push(entry);
                }
            }
        }

        let i_status = visited
            .iter()
            .position(|(r, l)| *r == egui::accesskit::Role::Status && l.contains("Scanning C:"))
            .unwrap_or_else(|| panic!("expected clipped status-live in visited: {visited:?}"));
        let i_stop = visited
            .iter()
            .position(|(r, l)| *r == egui::accesskit::Role::Button && l == "Stop")
            .unwrap_or_else(|| panic!("expected Stop button in visited: {visited:?}"));
        let i_ro = visited
            .iter()
            .position(|(r, l)| *r != egui::accesskit::Role::Status && l.is_empty())
            .unwrap_or_else(|| panic!("expected confirmation pill in visited: {visited:?}"));
        assert!(
            i_status < i_stop && i_stop < i_ro,
            "Tab order in header should be status-live -> Stop -> pill: {visited:?}"
        );

        // When unclipped (wide viewport), status-live stays hover-only and adds no Tab stop.
        let ctx_wide = egui::Context::default();
        ctx_wide.enable_accesskit();
        setup_style(&ctx_wide);
        let run_wide = |input: egui::RawInput| {
            let mut input = input;
            input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1400.0, 48.0)));
            let mut out = ctx_wide.run_ui(input, |ui| {
                egui::Panel::top("hdr-wide")
                    .exact_size(48.0)
                    .frame(
                        Frame::new()
                            .fill(ABYSS)
                            .inner_margin(Margin::symmetric(16, 0)),
                    )
                    .show(ui, |ui| app.header(ui, &mut Clicks::default()));
            });
            out.textures_delta.clear();
            out
        };
        let _ = run_wide(frame_input());
        let mut wide_visited: Vec<(egui::accesskit::Role, String)> = Vec::new();
        for _ in 0..8 {
            let out = run_wide(key_input(egui::Key::Tab, egui::Modifiers::NONE));
            if let (Some(fid), Some(update)) = (
                ctx_wide.memory(|m| m.focused()),
                out.platform_output.accesskit_update.as_ref(),
            ) {
                let ak_id = fid.accesskit_id();
                if let Some((_, node)) = update.nodes.iter().find(|(id, _)| *id == ak_id) {
                    let entry = (node.role(), sp(node.label().unwrap_or("")));
                    if wide_visited.first() == Some(&entry) {
                        break;
                    }
                    wide_visited.push(entry);
                }
            }
        }
        assert!(
            !wide_visited
                .iter()
                .any(|(r, _)| *r == egui::accesskit::Role::Status),
            "unclipped status-live must not add a Tab stop: {wide_visited:?}"
        );
        assert!(
            wide_visited
                .iter()
                .any(|(r, l)| *r == egui::accesskit::Role::Button && l == "Stop"),
            "Stop should remain focusable when status is unclipped: {wide_visited:?}"
        );
    }

    #[test]
    fn dock_focus_order_is_left_to_right_with_recovery_links() {
        let root_c = PathBuf::from(r"C:\");
        let f0 = sample_cache_finding("DirectX shader cache", 500_000_000, &root_c);
        let mut app = app_with(KnownDirs::default(), root_c, f0);
        app.scans_running = 0;
        app.auto_done = true;
        app.last_clean = Some(Cleaned {
            first_issue: Some(0),
            drive: 0,
            deleted: 100_000_000,
            recycled: 200_000_000,
            left: 50_000_000,
            problems: 1,
            refused: 0,
            stopped: false,
        });

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        setup_style(&ctx);

        let run_dock = |input: egui::RawInput, app: &MopperApp| {
            let mut input = input;
            input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 68.0)));
            let mut clicks = Clicks::default();
            let mut out = ctx.run_ui(input, |ui| {
                egui::Panel::bottom("dock-test")
                    .exact_size(68.0)
                    .frame(
                        Frame::new()
                            .fill(DEEP)
                            .inner_margin(Margin::symmetric(16, 0)),
                    )
                    .show(ui, |ui| app.dock(ui, &mut clicks));
            });
            out.textures_delta.clear();
            (out, clicks)
        };

        // Initial frame to register focusable dock widgets.
        let _ = run_dock(frame_input(), &app);

        let mut visited: Vec<(egui::accesskit::Role, String)> = Vec::new();
        for _ in 0..10 {
            let (out, _) = run_dock(key_input(egui::Key::Tab, egui::Modifiers::NONE), &app);
            if let (Some(fid), Some(update)) = (
                ctx.memory(|m| m.focused()),
                out.platform_output.accesskit_update.as_ref(),
            ) {
                let ak_id = fid.accesskit_id();
                if let Some((_, node)) = update.nodes.iter().find(|(id, _)| *id == ak_id) {
                    let entry = (node.role(), sp(node.label().unwrap_or("")));
                    if visited.first() == Some(&entry) {
                        break;
                    }
                    visited.push(entry);
                }
            }
        }

        let pos = |role: egui::accesskit::Role, needle: &str| {
            visited
                .iter()
                .position(|(r, l)| *r == role && l.contains(needle))
                .unwrap_or_else(|| {
                    panic!("expected ({role:?}, *{needle}*) in visited: {visited:?}")
                })
        };

        let i_details = pos(egui::accesskit::Role::Link, "Open details");
        let i_bin = pos(egui::accesskit::Role::Link, "Open Recycle Bin");
        let i_scan = pos(egui::accesskit::Role::Button, "Scan again");
        let i_clean = pos(egui::accesskit::Role::Button, "Clean ");

        assert!(
            i_details < i_bin && i_bin < i_scan && i_scan < i_clean,
            "Tab order in dock should move left-to-right (Open details -> Open Recycle Bin -> Scan again -> Clean): {visited:?}"
        );

        // Entering confirm mode keeps double-tap safety by moving focus to Cancel.
        app.last_clean = None;
        ctx.memory_mut(|m| m.request_focus(dock_clean_id()));
        let _ = run_dock(frame_input(), &app);
        let (_, clicks) = run_dock(key_input(egui::Key::Enter, egui::Modifiers::NONE), &app);
        assert!(
            matches!(clicks.clean, Some(CleanClick::Ask)),
            "Enter on dock clean button should request confirmation"
        );
        app.apply(clicks);
        assert!(matches!(app.clean_state, CleanState::Confirm));
        let (out, _) = run_dock(frame_input(), &app);
        let focused_label = ctx
            .memory(|m| m.focused())
            .and_then(|fid| {
                out.platform_output
                    .accesskit_update
                    .as_ref()?
                    .nodes
                    .iter()
                    .find(|(id, _)| *id == fid.accesskit_id())
                    .and_then(|(_, n)| n.label().map(sp))
            })
            .unwrap_or_default();
        assert_eq!(
            focused_label, "Cancel",
            "entering confirm mode must focus Cancel for double-tap safety"
        );
    }

    #[test]
    fn opened_personal_data_rows_do_not_overlap_and_align_vertically() {
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
            ..Default::default()
        };

        let mut rows: Vec<(Rect, Rect, Rect)> = Vec::new();
        let mut out = ctx.run_ui(input, |ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                for label in ["Saved games · 14 MB · kept", "Profiles · 8 MB · kept"] {
                    ui.horizontal(|ui| {
                        ui.set_min_height(MIN_TARGET);
                        let lbl = ui.label(RichText::new(label).size(12.0).color(FOAM));
                        let inc = link_color_response(ui, "Include it", 12.0, SHALLOWS);
                        let show = link_color_response(ui, "Show", 12.0, SHALLOWS);
                        rows.push((lbl.rect, inc.rect, show.rect));
                    });
                }
            });
        });
        out.textures_delta.clear();

        assert_eq!(rows.len(), 2);
        for (idx, &(lbl, inc, show)) in rows.iter().enumerate() {
            assert!(
                inc.width() >= MIN_TARGET && inc.height() >= MIN_TARGET,
                "row {idx} Include it rect {inc:?} < 24x24"
            );
            assert!(
                show.width() >= MIN_TARGET && show.height() >= MIN_TARGET,
                "row {idx} Show rect {show:?} < 24x24"
            );
            assert!(
                !inc.intersects(show),
                "row {idx} Include it {inc:?} overlaps Show {show:?}"
            );
            assert!(
                (lbl.center().y - inc.center().y).abs() < 0.5,
                "row {idx} label center {} misaligned with link center {}",
                lbl.center().y,
                inc.center().y
            );
            assert!(
                (inc.center().y - show.center().y).abs() < 0.5,
                "row {idx} Include it center {} misaligned with Show center {}",
                inc.center().y,
                show.center().y
            );
        }

        let (_, inc0, show0) = rows[0];
        let (_, inc1, show1) = rows[1];
        assert!(
            !inc0.intersects(inc1),
            "stacked Include it links overlap vertically"
        );
        assert!(
            !show0.intersects(show1),
            "stacked Show links overlap vertically"
        );
        let gap = inc1.min.y - inc0.max.y;
        assert!(
            gap >= 3.9,
            "expected ~4.0px vertical gap between stacked rows, got {gap}"
        );
        let c2c = inc1.center().y - inc0.center().y;
        assert!(
            c2c >= 27.9,
            "expected >= 28.0px center-to-center spacing, got {c2c}"
        );
    }

    fn draw_frame(
        ctx: &egui::Context,
        app: &mut MopperApp,
        close_requested: bool,
        events: Vec<egui::Event>,
    ) -> (Vec<egui::ViewportCommand>, Vec<String>) {
        fn texts(s: &egui::Shape, out: &mut Vec<String>) {
            match s {
                egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
                _ => {}
            }
        }
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1180.0, 760.0))),
            events,
            ..Default::default()
        };
        if close_requested {
            let mut info = egui::ViewportInfo::default();
            info.events.push(egui::ViewportEvent::Close);
            input.viewports.insert(egui::ViewportId::ROOT, info);
        }
        let mut out = ctx.run_ui(input, |ui| app.draw(ui));
        out.textures_delta.clear();
        let cmds = out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|vo| vo.commands.clone())
            .unwrap_or_default();
        let mut painted_texts = Vec::new();
        out.shapes
            .iter()
            .for_each(|c| texts(&c.shape, &mut painted_texts));
        (cmds, painted_texts.into_iter().map(|t| sp(&t)).collect())
    }

    fn esc_key_event() -> egui::Event {
        egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn close_guard_intercepts_active_cleaning_and_dismisses_on_escape() {
        let mut app = showcase();
        app.open_row = Some(0);
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let mut log = clean::Log::default();
        log.deleted.add("a.db".into(), 440 * MB_);
        log.recycled.add("b.dat".into(), 320 * MB_);
        app.clean_state = CleanState::Running {
            handle: Some(std::thread::spawn(move || {
                let _ = rx.recv();
                CleanResult {
                    outcomes: Vec::new(),
                    bin: None,
                    stopped: false,
                }
            })),
            logs: vec![(0, Arc::new(Mutex::new(log)))],
            cancel: cancel.clone(),
            stopping: false,
        };

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let (cmds, text) = draw_frame(&ctx, &mut app, true, vec![]);
        assert!(
            cmds.contains(&egui::ViewportCommand::CancelClose),
            "expected CancelClose, got {cmds:?}"
        );
        assert_eq!(app.close_guard, CloseGuard::Prompt);
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(close_guard_keep_id()),
            "focus should land on primary Keep running button"
        );

        // Next frame paints the overlay with live deleted & recycled totals.
        let (cmds2, text2) = draw_frame(&ctx, &mut app, false, vec![]);
        assert!(cmds2.is_empty(), "unexpected viewport commands: {cmds2:?}");
        let joined = text2.join("\n");
        assert!(
            joined.contains("Cleaning is still running"),
            "missing title in {text:?} / {text2:?}"
        );
        assert!(
            joined.contains("Deleted 440 MB and recycled 320 MB so far."),
            "missing live progress in {joined}"
        );
        assert!(joined.contains("Press Esc to keep running."), "{joined}");
        assert!(text2.iter().any(|t| t == "Stop and close"), "{text2:?}");
        assert!(text2.iter().any(|t| t == "Keep running"), "{text2:?}");

        // Repeated close clicks while prompted stay in Prompt and cancel close.
        let (cmds_repeat, _) = draw_frame(&ctx, &mut app, true, vec![]);
        assert!(cmds_repeat.contains(&egui::ViewportCommand::CancelClose));
        assert_eq!(app.close_guard, CloseGuard::Prompt);

        // Pressing Escape dismisses the prompt without cancelling the worker or closing open_row.
        let _ = draw_frame(&ctx, &mut app, false, vec![esc_key_event()]);
        assert_eq!(app.close_guard, CloseGuard::Idle);
        assert!(
            !cancel.load(Ordering::Relaxed),
            "Escape must not cancel cleaning"
        );
        assert_eq!(
            app.open_row,
            Some(0),
            "Escape on CloseGuard prompt must not leak to underlying open_row"
        );

        let _ = tx.send(());
        app.finish_cleaning();
    }

    #[test]
    fn close_guard_intercepts_active_retry_and_shows_folder_counts() {
        let mut app = showcase();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let (_m_tx, m_rx) = std::sync::mpsc::channel();
        app.retry = Some(RetryState {
            handle: Some(std::thread::spawn(move || {
                let _ = rx.recv();
                Ok(0)
            })),
            jobs: Vec::new(),
            rx: m_rx,
            results: vec![None; 3],
            done: 1,
            cancel: elevated::RetryCancel::new(),
            cancelling: false,
        });

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let (cmds, _) = draw_frame(&ctx, &mut app, true, vec![]);
        assert!(cmds.contains(&egui::ViewportCommand::CancelClose));
        assert_eq!(app.close_guard, CloseGuard::Prompt);

        let (_, text) = draw_frame(&ctx, &mut app, false, vec![]);
        let joined = text.join("\n");
        assert!(
            joined.contains("Measuring as administrator is still running"),
            "{joined}"
        );
        assert!(
            joined.contains("Measured 1 of 3 folders so far."),
            "{joined}"
        );
        assert!(text.iter().any(|t| t == "Keep measuring"), "{text:?}");
        assert!(text.iter().any(|t| t == "Stop and close"), "{text:?}");

        // Clicking Keep running returns to Idle without cancelling retry.
        app.apply(Clicks {
            close_guard: Some(CloseGuardClick::KeepRunning),
            ..Default::default()
        });
        assert_eq!(app.close_guard, CloseGuard::Idle);
        assert!(
            !app.retry.as_ref().unwrap().cancel.is_cancelled(),
            "Keep measuring must not cancel retry"
        );

        let _ = tx.send(());
        app.finish_retry();
    }

    #[test]
    fn close_guard_does_not_intercept_idle_scan_inspect_or_looking() {
        let ctx = egui::Context::default();
        setup_style(&ctx);

        // Idle
        let mut idle = showcase();
        let (cmds, _) = draw_frame(&ctx, &mut idle, true, vec![]);
        assert!(!cmds.contains(&egui::ViewportCommand::CancelClose));
        assert_eq!(idle.close_guard, CloseGuard::Idle);

        // Active scan
        let mut scanning = showcase();
        scanning.scans_running = 1;
        let (cmds, _) = draw_frame(&ctx, &mut scanning, true, vec![]);
        assert!(!cmds.contains(&egui::ViewportCommand::CancelClose));
        assert_eq!(scanning.close_guard, CloseGuard::Idle);

        // Active InspectWalk
        let mut inspecting = showcase();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        inspecting.inspected = Some(InspectedFolder {
            root_path: PathBuf::from(r"C:\Temp"),
            rel_path: vec![],
            cache: None,
            show_all: false,
            stage: InspectStage::Measuring {
                preview: None,
                walk: InspectWalk {
                    handle: Some(std::thread::spawn(move || {
                        let _ = rx.recv();
                        (DirNode::default(), vec![])
                    })),
                    cancel: Arc::new(AtomicBool::new(false)),
                    counters: Arc::new(walk::Counters::default()),
                },
            },
        });
        let (cmds, _) = draw_frame(&ctx, &mut inspecting, true, vec![]);
        assert!(!cmds.contains(&egui::ViewportCommand::CancelClose));
        assert_eq!(inspecting.close_guard, CloseGuard::Idle);
        let _ = tx.send(());

        // Active Stage::Looking
        let (l_tx, l_rx) = std::sync::mpsc::channel::<()>();
        let mut looking = uninstall_showcase(Stage::Looking(std::thread::spawn(move || {
            let _ = l_rx.recv();
            uninstall::Left::default()
        })));
        let (cmds, _) = draw_frame(&ctx, &mut looking, true, vec![]);
        assert!(!cmds.contains(&egui::ViewportCommand::CancelClose));
        assert_eq!(looking.close_guard, CloseGuard::Idle);
        let _ = l_tx.send(());
    }

    #[test]
    fn close_guard_stop_and_close_drains_cleaning_and_saves_history() {
        let (base, dirs, ex) = setup("close-guard-clean-drain");
        let hist_dir = base.join("hist");
        std::fs::create_dir_all(&hist_dir).unwrap();
        let mut app = app_with(dirs, base.clone(), scanned(vec![ex.clone()]));
        app.clock = || 1_765_000_000;
        app.cal = history::utc_date;
        app.history.dir = Some(hist_dir.clone());
        app.history.state = history::Loaded::On(history::History::new(1_765_000_000));

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = cancel.clone();
        let log: CleanLog = Arc::new(Mutex::new(clean::Log::default()));
        let log_worker = log.clone();
        let finding_bytes = app.findings[0].bytes;
        app.clean_state = CleanState::Running {
            handle: Some(std::thread::spawn(move || {
                while !cancel_worker.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let mut l = log_worker.lock().unwrap();
                l.deleted.add("thumbcache_32.db".into(), 50);
                let done = l.clone();
                drop(l);
                CleanResult {
                    outcomes: vec![(0, Ok(Receipt::stopped_partway(finding_bytes, done)))],
                    bin: None,
                    stopped: true,
                }
            })),
            logs: vec![(0, log)],
            cancel: cancel.clone(),
            stopping: false,
        };

        let ctx = egui::Context::default();
        setup_style(&ctx);

        // 1. Close requested -> Prompt
        let (cmds, _) = draw_frame(&ctx, &mut app, true, vec![]);
        assert!(cmds.contains(&egui::ViewportCommand::CancelClose));
        assert_eq!(app.close_guard, CloseGuard::Prompt);

        // 2. Click "Stop and close" -> Draining, cancel flag & stopping set
        app.apply_with_ctx(
            Clicks {
                close_guard: Some(CloseGuardClick::StopAndClose),
                ..Default::default()
            },
            Some(&ctx),
        );
        assert!(matches!(app.close_guard, CloseGuard::Draining { .. }));
        assert!(cancel.load(Ordering::Relaxed));
        assert!(matches!(
            app.clean_state,
            CleanState::Running { stopping: true, .. }
        ));

        // 3. Repeated Escape or close request while draining does not cancel drain
        let (cmds_drain, text_drain) = draw_frame(&ctx, &mut app, true, vec![esc_key_event()]);
        if matches!(app.close_guard, CloseGuard::Draining { .. }) {
            assert!(cmds_drain.contains(&egui::ViewportCommand::CancelClose));
            assert!(
                text_drain.iter().any(|t| t == "Stopping cleanup…"),
                "{text_drain:?}"
            );
        }

        // 4. Poll until worker finishes -> finish_cleaning() + remember_cleaned() -> ReadyToClose + Close
        let start = Instant::now();
        let mut saw_close = cmds_drain.contains(&egui::ViewportCommand::Close);
        while app.close_guard != CloseGuard::ReadyToClose {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "drain timed out in {:?}",
                app.close_guard
            );
            std::thread::sleep(Duration::from_millis(5));
            let (cmds_poll, _) = draw_frame(&ctx, &mut app, false, vec![]);
            if cmds_poll.contains(&egui::ViewportCommand::Close) {
                saw_close = true;
            }
        }
        assert!(saw_close, "expected ViewportCommand::Close after drain");
        assert!(matches!(app.clean_state, CleanState::Idle));
        assert!(app.last_clean.as_ref().is_some_and(|c| c.stopped));

        // History file persisted the cleaned record (saves run on the
        // history worker; closing the window drains it, as on_exit does).
        app.flush_history();
        let loaded = history::load(&hist_dir);
        let history::Loaded::On(h) = loaded else {
            panic!("expected history file to be saved");
        };
        assert!(
            !h.cleaned.is_empty(),
            "expected remember_cleaned() to persist cleanup history"
        );

        // 5. Subsequent close_requested in ReadyToClose is NOT cancelled.
        let (cmds_final, _) = draw_frame(&ctx, &mut app, true, vec![]);
        assert!(!cmds_final.contains(&egui::ViewportCommand::CancelClose));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn close_guard_stop_and_close_drains_retry_and_saves_history() {
        let base =
            std::env::temp_dir().join(format!("mopper-close-guard-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let hist_dir = base.join("hist");
        std::fs::create_dir_all(&hist_dir).unwrap();

        let (mut app, _) = bare_app(KnownDirs::default());
        app.auto_done = true;
        app.clock = || 1_765_000_000;
        app.cal = history::utc_date;
        app.history.dir = Some(hist_dir.clone());
        app.history.state = history::Loaded::On(history::History::new(1_765_000_000));
        let denied_path = base.join("Protected");
        app.drives.push(DriveState {
            info: test_drive(&base),
            tree: DirNode {
                name: base.display().to_string(),
                ..Default::default()
            },
            root_files: vec![],
            status: DriveStatus::Done(1.0),
            denied: vec![denied_path.clone()],
        });

        let cancel = elevated::RetryCancel::new();
        let cancel_worker = cancel.clone();
        let (m_tx, m_rx) = std::sync::mpsc::channel();
        let job = RetryJob {
            job: elevated::Job {
                path: denied_path.clone(),
                older_than: 0,
            },
            targets: vec![RetryTarget::Drive(0)],
        };
        app.retry = Some(RetryState {
            handle: Some(std::thread::spawn(move || {
                let _ = m_tx.send((
                    0,
                    elevated::Measured {
                        bytes: 512 * MB_,
                        files: 10,
                        newest: 0,
                        unreadable: 0,
                        listed: true,
                    },
                ));
                while !cancel_worker.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(elevated::Failure::Cancelled)
            })),
            jobs: vec![job],
            rx: m_rx,
            results: vec![None],
            done: 0,
            cancel: cancel.clone(),
            cancelling: false,
        });

        let ctx = egui::Context::default();
        setup_style(&ctx);

        let (cmds, _) = draw_frame(&ctx, &mut app, true, vec![]);
        assert!(cmds.contains(&egui::ViewportCommand::CancelClose));
        assert_eq!(app.close_guard, CloseGuard::Prompt);

        app.apply_with_ctx(
            Clicks {
                close_guard: Some(CloseGuardClick::StopAndClose),
                ..Default::default()
            },
            Some(&ctx),
        );
        assert!(matches!(app.close_guard, CloseGuard::Draining { .. }));
        assert!(cancel.is_cancelled());

        let start = Instant::now();
        let mut saw_close = false;
        while app.close_guard != CloseGuard::ReadyToClose {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
            let (cmds_poll, _) = draw_frame(&ctx, &mut app, false, vec![]);
            if cmds_poll.contains(&egui::ViewportCommand::Close) {
                saw_close = true;
            }
        }
        assert!(
            saw_close,
            "expected ViewportCommand::Close after retry drain"
        );
        assert!(app.retry.is_none());
        assert!(
            app.drives[0].denied.is_empty(),
            "completed retry folder should have been applied"
        );
        assert!(app.history.recorded_once, "remember() should have run");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn close_guard_resets_to_idle_when_worker_finishes_naturally_during_prompt() {
        let mut app = showcase();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        app.clean_state = CleanState::Running {
            handle: Some(std::thread::spawn(move || {
                let _ = rx.recv();
                CleanResult {
                    outcomes: Vec::new(),
                    bin: None,
                    stopped: false,
                }
            })),
            logs: Vec::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        };

        let ctx = egui::Context::default();
        setup_style(&ctx);

        let (cmds, _) = draw_frame(&ctx, &mut app, true, vec![]);
        assert!(cmds.contains(&egui::ViewportCommand::CancelClose));
        assert_eq!(app.close_guard, CloseGuard::Prompt);

        // Worker finishes naturally while prompt is displayed.
        let _ = tx.send(());
        let start = Instant::now();
        while app.close_guard != CloseGuard::Idle {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
            let (cmds_poll, _) = draw_frame(&ctx, &mut app, false, vec![]);
            assert!(
                !cmds_poll.contains(&egui::ViewportCommand::Close),
                "natural completion during Prompt should not close the window"
            );
        }
        assert!(matches!(app.clean_state, CleanState::Idle));
    }

    #[test]
    fn close_guard_draining_offers_close_anyway_after_grace_and_flushes_progress() {
        let (base, dirs, ex) = setup("close-guard-close-anyway");
        let hist_dir = base.join("hist");
        std::fs::create_dir_all(&hist_dir).unwrap();
        let mut app = app_with(dirs, base.clone(), scanned(vec![ex.clone()]));
        app.clock = || 1_765_000_000;
        app.cal = history::utc_date;
        app.history.dir = Some(hist_dir.clone());
        app.history.state = history::Loaded::On(history::History::new(1_765_000_000));

        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let mut log = clean::Log::default();
        log.deleted.add("thumbcache_32.db".into(), 64);
        let cancel = Arc::new(AtomicBool::new(true));
        app.clean_state = CleanState::Running {
            handle: Some(std::thread::spawn(move || {
                let _ = rx.recv();
                CleanResult {
                    outcomes: Vec::new(),
                    bin: None,
                    stopped: true,
                }
            })),
            logs: vec![(0, Arc::new(Mutex::new(log)))],
            cancel,
            stopping: true,
        };

        let ctx = egui::Context::default();
        setup_style(&ctx);

        // Before 5s grace: "Close anyway" is NOT shown.
        app.close_guard = CloseGuard::Draining {
            started: Instant::now(),
        };
        let (_, text_before) = draw_frame(&ctx, &mut app, false, vec![]);
        assert!(
            !text_before.iter().any(|t| t == "Close anyway"),
            "Close anyway should not appear before 5s: {text_before:?}"
        );

        // After 5s grace: "Close anyway" IS shown.
        app.close_guard = CloseGuard::Draining {
            started: Instant::now() - Duration::from_secs(6),
        };
        let (_, text_after) = draw_frame(&ctx, &mut app, false, vec![]);
        assert!(
            text_after.iter().any(|t| t == "Close anyway"),
            "Close anyway should appear after 5s: {text_after:?}"
        );

        // Triggering CloseAnyway snapshots CleanLog via after_stop(), saves history,
        // sets ReadyToClose, and emits ViewportCommand::Close without blocking on rx.
        app.apply_with_ctx(
            Clicks {
                close_guard: Some(CloseGuardClick::CloseAnyway),
                ..Default::default()
            },
            Some(&ctx),
        );
        assert_eq!(app.close_guard, CloseGuard::ReadyToClose);
        assert!(matches!(app.clean_state, CleanState::Idle));
        assert_eq!(app.last_clean.as_ref().map(|c| c.deleted), Some(64));
        app.flush_history();
        let history::Loaded::On(h) = history::load(&hist_dir) else {
            panic!("expected history file to be saved on Close anyway");
        };
        assert!(!h.cleaned.is_empty());

        let (cmds, _) = draw_frame(&ctx, &mut app, true, vec![]);
        assert!(!cmds.contains(&egui::ViewportCommand::CancelClose));

        let _ = tx.send(());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cleaned_row_locks_checkbox_and_stays_openable() {
        use egui::accesskit::Role;

        let root = PathBuf::from(r"C:\");
        let (mut app, _tx) = bare_app(KnownDirs::default());
        app.drives.push(DriveState {
            info: test_drive(&root),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(1.0),
            denied: vec![],
        });
        let f0 = sample_cache_finding("Windows thumbnail cache", 412 * 1024 * 1024, &root);
        let f1 = sample_cache_finding("Chrome cache", 185 * 1024 * 1024, &root);
        app.order[Group::CachesTemp as usize].extend([0, 1]);
        app.checked.extend([true, false]);
        app.outcome.extend([None, None]);
        app.findings.extend([f0, f1]);
        app.scans_running = 0;
        app.auto_done = true;

        assert!(app.is_row_selectable(0));
        assert!(app.is_row_selectable(1));

        let mut r = Receipt {
            measured: 412 * 1024 * 1024,
            ..Default::default()
        };
        r.deleted.files = 1_240;
        r.deleted.bytes = 412 * 1024 * 1024;
        app.after_clean(0, &r);
        app.outcome[0] = Some(Ok(r));

        assert!(!app.is_row_selectable(0));
        assert!(app.is_row_selectable(1));
        assert!(!app.checked[0]);

        // Toggling a cleaned row via click/keyboard leaves it unchecked.
        app.apply(Clicks {
            toggle_check: Some(0),
            ..Default::default()
        });
        assert!(!app.checked[0]);

        // Opening the cleaned row still works and shows its receipt.
        app.apply(Clicks {
            toggle_open: Some(0),
            ..Default::default()
        });
        assert_eq!(app.open_row, Some(0));

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        setup_style(&ctx);
        let out = step(&ctx, frame_input(), &mut app);
        let update = out
            .platform_output
            .accesskit_update
            .expect("AccessKit tree update should be emitted");
        let nodes: Vec<&egui::accesskit::Node> = update.nodes.iter().map(|(_, n)| n).collect();

        assert!(
            !nodes.iter().any(|n| n.role() == Role::CheckBox
                && n.label() == Some("Select Windows thumbnail cache")),
            "cleaned row must not expose a Role::CheckBox"
        );
        assert!(
            nodes.iter().any(|n| n.role() == Role::DisclosureTriangle
                && n.label()
                    .is_some_and(|l| l.starts_with("Windows thumbnail cache"))
                && n.is_expanded() == Some(true)),
            "cleaned row must keep its Role::DisclosureTriangle and remain openable"
        );
        assert!(
            nodes
                .iter()
                .any(|n| n.role() == Role::CheckBox && n.label() == Some("Select Chrome cache")),
            "uncleaned sibling row must keep its Role::CheckBox"
        );

        let receipt_text = painted(|ui| app.opened(ui, 0, &mut Clicks::default()));
        assert!(
            receipt_text.iter().any(|t| t == "What happened"),
            "opened cleaned row should display its receipt: {receipt_text:?}"
        );
    }

    #[test]
    fn group_box_toggles_only_uncleaned_verified_rows_and_disables_when_all_cleaned() {
        use egui::accesskit::{Role, Toggled};

        let root = PathBuf::from(r"C:\");
        let (mut app, _tx) = bare_app(KnownDirs::default());
        app.drives.push(DriveState {
            info: test_drive(&root),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(1.0),
            denied: vec![],
        });
        let f0 = sample_cache_finding("Windows thumbnail cache", 412 * 1024 * 1024, &root);
        let f1 = sample_cache_finding("Chrome cache", 185 * 1024 * 1024, &root);
        assert!(f0.default_selected() && f1.default_selected());
        app.order[Group::CachesTemp as usize].extend([0, 1]);
        app.checked.extend([true, false]);
        app.outcome.extend([None, None]);
        app.findings.extend([f0, f1]);
        app.scans_running = 0;
        app.auto_done = true;

        // Clean row 0; row 1 remains uncleaned and unchecked.
        let mut r0 = Receipt {
            measured: 412 * 1024 * 1024,
            ..Default::default()
        };
        r0.deleted.bytes = 412 * 1024 * 1024;
        app.after_clean(0, &r0);
        app.outcome[0] = Some(Ok(r0));

        // Toggling the group box ticks only row 1, never row 0.
        app.apply(Clicks {
            group_box: Some(Group::CachesTemp),
            ..Default::default()
        });
        assert!(!app.checked[0]);
        assert!(app.checked[1]);

        // Toggling again unticks row 1 while row 0 stays unchecked.
        app.apply(Clicks {
            group_box: Some(Group::CachesTemp),
            ..Default::default()
        });
        assert!(!app.checked[0]);
        assert!(!app.checked[1]);

        // Clean row 1 as well: now no verified uncleaned rows remain.
        let mut r1 = Receipt {
            measured: 185 * 1024 * 1024,
            ..Default::default()
        };
        r1.deleted.bytes = 185 * 1024 * 1024;
        app.after_clean(1, &r1);
        app.outcome[1] = Some(Ok(r1));

        // Group checkbox renders disabled in AccessKit with rec_total == 0.
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        setup_style(&ctx);
        let out = step(&ctx, frame_input(), &mut app);
        let update = out
            .platform_output
            .accesskit_update
            .expect("AccessKit tree update should be emitted");
        let group_cb = update
            .nodes
            .iter()
            .find_map(|(_, n)| {
                (n.role() == Role::CheckBox
                    && n.label()
                        .is_some_and(|l| l.contains("verified caches & temporary files")))
                .then_some(n)
            })
            .expect("group checkbox should be present");
        assert!(
            group_cb.is_disabled(),
            "group checkbox must be disabled when all verified rows are cleaned"
        );
        assert_eq!(group_cb.toggled(), Some(Toggled::False));

        // Clicking group_box when all verified rows are cleaned is a no-op.
        app.apply(Clicks {
            group_box: Some(Group::CachesTemp),
            ..Default::default()
        });
        assert!(!app.checked[0]);
        assert!(!app.checked[1]);
    }

    #[test]
    fn cleaned_row_never_affects_dock_selection_or_overwrites_receipt() {
        let _chrome_guard = CHROME_PROCESS.lock().unwrap_or_else(|e| e.into_inner());
        let (base, dirs, ex) = setup("lock-cleaned-receipt");
        let chrome_profile = dirs
            .local_appdata
            .as_ref()
            .unwrap()
            .join("Google")
            .join("Chrome")
            .join("User Data")
            .join("Default");
        let chrome_cache = chrome_profile.join("Cache");
        std::fs::create_dir_all(chrome_profile.join("GPUCache")).unwrap();
        std::fs::create_dir_all(&chrome_cache).unwrap();
        fs_write(&ex.join("thumbcache_32.db"), 400);
        write(&chrome_cache.join("data_0"), 250);
        settle();

        let f0 = scanned(vec![ex.clone()]);
        let mut f1 = crate::clean::tests::finding_for(vec![chrome_cache.clone()], "chromium");
        f1.app = "Google Chrome".into();
        f1.title = "Google Chrome cache".into();
        f1.bytes = 250;
        f1.files = 1;
        f1.measured_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let mut app = app_with(dirs, base.clone(), f0);
        app.order[Group::CachesTemp as usize].push(1);
        app.checked.push(false);
        app.outcome.push(None);
        app.finding_drive.push(0);
        app.findings.push(f1);

        // Clean row 0 first.
        app.start_cleaning();
        let start = Instant::now();
        while !matches!(&app.clean_state, CleanState::Running { handle, .. } if handle.as_ref().is_some_and(|h| h.is_finished()))
        {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "first cleaner never finished"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        app.finish_cleaning();
        assert!(matches!(
            &app.outcome[0],
            Some(Ok(r)) if r.deleted.files == 1 && r.deleted.bytes == 400
        ));
        assert!(!app.checked[0]);

        // Even if row 0 were somehow checked and had leftover bytes, selection()
        // and cleanable_selection() exclude it.
        app.findings[0].bytes = 123;
        app.checked[0] = true;
        app.checked[1] = true;
        let sel = app.selection();
        assert_eq!(sel.now, 250);
        assert_eq!(sel.can_now, 250);
        assert_eq!(app.cleanable_selection(), vec![1]);

        // Cleaning row 1 must not re-clean row 0 or overwrite its receipt.
        app.start_cleaning();
        let start = Instant::now();
        while !matches!(&app.clean_state, CleanState::Running { handle, .. } if handle.as_ref().is_some_and(|h| h.is_finished()))
        {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "second cleaner never finished"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        app.finish_cleaning();

        assert!(
            matches!(
                &app.outcome[0],
                Some(Ok(r)) if r.deleted.files == 1 && r.deleted.bytes == 400
            ),
            "prior receipt for row 0 must be preserved, got {:?}",
            app.outcome[0]
        );
        assert!(
            matches!(
                &app.outcome[1],
                Some(Ok(r)) if r.deleted.files == 1 && r.deleted.bytes == 250
            ),
            "row 1 should be cleaned normally, got {:?}",
            app.outcome[1]
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn clean_state_and_retry_state_cancel_on_drop() {
        let clean_cancel = Arc::new(AtomicBool::new(false));
        let (c_tx, c_rx) = std::sync::mpsc::channel::<()>();
        {
            let _state = CleanState::Running {
                handle: Some(std::thread::spawn(move || {
                    let _ = c_rx.recv();
                    CleanResult {
                        outcomes: Vec::new(),
                        bin: None,
                        stopped: true,
                    }
                })),
                logs: Vec::new(),
                cancel: clean_cancel.clone(),
                stopping: false,
            };
            assert!(!clean_cancel.load(Ordering::Relaxed));
        }
        assert!(
            clean_cancel.load(Ordering::Relaxed),
            "dropping CleanState::Running must set cancel flag"
        );
        let _ = c_tx.send(());

        let retry_cancel = elevated::RetryCancel::new();
        let (r_tx, r_rx) = std::sync::mpsc::channel::<()>();
        let (_m_tx, m_rx) = std::sync::mpsc::channel();
        {
            let _state = RetryState {
                handle: Some(std::thread::spawn(move || {
                    let _ = r_rx.recv();
                    Err(elevated::Failure::Cancelled)
                })),
                jobs: Vec::new(),
                rx: m_rx,
                results: Vec::new(),
                done: 0,
                cancel: retry_cancel.clone(),
                cancelling: false,
            };
            assert!(!retry_cancel.is_cancelled());
        }
        assert!(
            retry_cancel.is_cancelled(),
            "dropping RetryState must cancel retry"
        );
        let _ = r_tx.send(());
    }

    #[test]
    fn refused_row_remains_selectable_and_supports_inline_retry() {
        let root = PathBuf::from(r"C:\");
        let (mut app, _tx) = bare_app(KnownDirs::default());
        app.drives.push(DriveState {
            info: test_drive(&root),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(1.0),
            denied: vec![],
        });
        let f0 = sample_cache_finding("Chrome cache", 185 * 1024 * 1024, &root);
        app.order[Group::CachesTemp as usize].push(0);
        app.checked.push(true);
        app.outcome.push(Some(Err(CleanError::Refused(
            crate::clean::Refused::AppRunning {
                app: "Chrome".into(),
                exe: "chrome.exe".into(),
            },
        ))));
        app.findings.push(f0);
        app.scans_running = 0;
        app.auto_done = true;

        assert!(app.is_row_selectable(0));

        app.apply(Clicks {
            retry_clean: Some(0),
            ..Default::default()
        });
        assert!(matches!(app.clean_state, CleanState::Confirm));
        assert_eq!(app.retry_only, Some(0));
        assert_eq!(app.cleanable_selection(), vec![0]);
        assert_eq!(app.selection().can_now, 185 * 1024 * 1024);
    }

    fn run_a11y_panel(
        ctx: &egui::Context,
        size: Vec2,
        time: f64,
        draw: impl FnMut(&mut Ui),
    ) -> egui::accesskit::TreeUpdate {
        ctx.enable_accesskit();
        let mut input = idle_input(size);
        input.time = Some(time);
        let out = run_frame(ctx, input, draw);
        out.platform_output
            .accesskit_update
            .expect("AccessKit tree update should be emitted")
    }

    #[test]
    fn history_warning_card_emits_assertive_live_alert_for_unreadable_and_save_error_states() {
        use egui::accesskit::{Live, Role};

        let (mut app, _tx) = bare_app(KnownDirs::default());
        app.history.state = history::Loaded::Unreadable("corrupt header".into());
        app.history.save_error = None;

        let ctx = egui::Context::default();
        setup_style(&ctx);

        let u1 = run_a11y_panel(&ctx, Vec2::new(720.0, 240.0), 0.0, |ui| {
            app.history_warning_card(ui, &mut Clicks::default());
        });
        let alerts1: Vec<_> = u1
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Alert)
            .collect();
        assert_eq!(
            alerts1.len(),
            1,
            "unreadable history card should emit one Role::Alert"
        );
        let (id1, n1) = alerts1[0];
        assert_eq!(n1.live(), Some(Live::Assertive));
        assert!(n1.is_live_atomic());
        let label1 = n1.label().expect("alert should have label");
        assert!(
            label1.contains("History · can't be read") && label1.contains("corrupt header"),
            "unexpected unreadable alert label: {label1:?}"
        );
        assert!(
            ctx.memory(|m| m.focused()).is_none(),
            "showing history alert must not steal focus"
        );

        // Repaint with unchanged error: stable NodeId and identical label.
        let u2 = run_a11y_panel(&ctx, Vec2::new(720.0, 240.0), 0.5, |ui| {
            app.history_warning_card(ui, &mut Clicks::default());
        });
        let alerts2: Vec<_> = u2
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Alert)
            .collect();
        assert_eq!(alerts2.len(), 1);
        assert_eq!(
            alerts2[0].0, *id1,
            "alert NodeId must stay stable on repaint"
        );
        assert_eq!(alerts2[0].1.label(), Some(label1));

        // Add secondary save error while still unreadable: same NodeId, combined text.
        app.history.save_error = Some("disk full".into());
        let u3 = run_a11y_panel(&ctx, Vec2::new(720.0, 240.0), 1.0, |ui| {
            app.history_warning_card(ui, &mut Clicks::default());
        });
        let alerts3: Vec<_> = u3
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Alert)
            .collect();
        assert_eq!(alerts3.len(), 1);
        assert_eq!(alerts3[0].0, *id1);
        assert_eq!(alerts3[0].1.live(), Some(Live::Assertive));
        assert!(alerts3[0].1.is_live_atomic());
        let label3 = alerts3[0].1.label().unwrap();
        assert!(
            label3.contains("History · can't be read")
                && label3.contains("corrupt header")
                && label3.contains("disk full"),
            "combined unreadable + save error label missing parts: {label3:?}"
        );

        // Save-error-only state: same NodeId, save-error heading and reason.
        app.history.state = history::Loaded::Off;
        app.history.save_error = Some("permission denied".into());
        let u4 = run_a11y_panel(&ctx, Vec2::new(720.0, 240.0), 1.5, |ui| {
            app.history_warning_card(ui, &mut Clicks::default());
        });
        let alerts4: Vec<_> = u4
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Alert)
            .collect();
        assert_eq!(alerts4.len(), 1);
        assert_eq!(alerts4[0].0, *id1);
        assert_eq!(alerts4[0].1.live(), Some(Live::Assertive));
        assert!(alerts4[0].1.is_live_atomic());
        assert_eq!(
            alerts4[0].1.label(),
            Some("History · couldn't be saved. permission denied")
        );
    }

    #[test]
    fn drive_prompt_card_emits_assertive_alert_only_for_failed_drives_across_layouts() {
        use egui::accesskit::{Live, Role};

        let root = PathBuf::from(r"D:\");
        let (app, _tx) = bare_app(KnownDirs::default());
        let mut drive = DriveState {
            info: test_drive(&root),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::NotScanned,
            denied: vec![],
        };

        let ctx = egui::Context::default();
        setup_style(&ctx);

        // DriveStatus::NotScanned must NOT emit an alert in either wide or narrow layouts.
        for size in [Vec2::new(800.0, 240.0), Vec2::new(300.0, 240.0)] {
            let u = run_a11y_panel(&ctx, size, 0.0, |ui| {
                app.drive_prompt_card(ui, &drive, &mut Clicks::default());
            });
            assert!(
                !u.nodes.iter().any(|(_, n)| n.role() == Role::Alert),
                "NotScanned drive card must not emit Role::Alert at {size:?}"
            );
        }

        // DriveStatus::Failed emits Role::Alert + Live::Assertive + atomic in wide layout.
        drive.status = DriveStatus::Failed("The device is not ready.".into());
        let u_wide = run_a11y_panel(&ctx, Vec2::new(800.0, 240.0), 1.0, |ui| {
            app.drive_prompt_card(ui, &drive, &mut Clicks::default());
        });
        let wide_alerts: Vec<_> = u_wide
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Alert)
            .collect();
        assert_eq!(wide_alerts.len(), 1);
        let (wide_id, wide_node) = wide_alerts[0];
        assert_eq!(wide_node.live(), Some(Live::Assertive));
        assert!(wide_node.is_live_atomic());
        assert_eq!(
            wide_node.label(),
            Some("D: couldn't be read. The device is not ready.")
        );
        assert!(
            ctx.memory(|m| m.focused()).is_none(),
            "drive failure alert must not steal focus"
        );

        // Narrow (vertical) layout keeps the exact same NodeId and label.
        let u_narrow = run_a11y_panel(&ctx, Vec2::new(300.0, 240.0), 1.5, |ui| {
            app.drive_prompt_card(ui, &drive, &mut Clicks::default());
        });
        let narrow_alerts: Vec<_> = u_narrow
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Alert)
            .collect();
        assert_eq!(narrow_alerts.len(), 1);
        assert_eq!(
            narrow_alerts[0].0, *wide_id,
            "drive failure alert NodeId must remain stable across wide and narrow layouts"
        );
        assert_eq!(narrow_alerts[0].1.live(), Some(Live::Assertive));
        assert!(narrow_alerts[0].1.is_live_atomic());
        assert_eq!(
            narrow_alerts[0].1.label(),
            Some("D: couldn't be read. The device is not ready.")
        );
    }

    #[test]
    fn what_happened_emits_assertive_alerts_for_errors_and_stops_and_no_live_region_for_ok() {
        use egui::accesskit::{Live, Role};

        let ctx = egui::Context::default();
        setup_style(&ctx);

        let err = CleanError::Refused(crate::clean::Refused::AppRunning {
            app: "Chrome".into(),
            exe: "chrome.exe".into(),
        });
        let expected_err_label = format!("Nothing was cleaned. {}", err.text());
        let outcome_err: Result<Receipt, CleanError> = Err(err);

        let u_err1 = run_a11y_panel(&ctx, Vec2::new(400.0, 300.0), 0.0, |ui| {
            what_happened(
                ui,
                0,
                &outcome_err,
                "C:",
                true,
                true,
                &mut Clicks::default(),
            );
        });
        let err_alerts1: Vec<_> = u_err1
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Alert)
            .collect();
        assert_eq!(err_alerts1.len(), 1);
        let (live_id, err_node) = err_alerts1[0];
        assert_eq!(err_node.live(), Some(Live::Assertive));
        assert!(err_node.is_live_atomic());
        assert_eq!(err_node.label(), Some(expected_err_label.as_str()));
        assert!(ctx.memory(|m| m.focused()).is_none());

        // Repaint of same Err keeps stable NodeId and label.
        let u_err2 = run_a11y_panel(&ctx, Vec2::new(400.0, 300.0), 0.5, |ui| {
            what_happened(
                ui,
                0,
                &outcome_err,
                "C:",
                true,
                true,
                &mut Clicks::default(),
            );
        });
        let err_alerts2: Vec<_> = u_err2
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Alert)
            .collect();
        assert_eq!(err_alerts2.len(), 1);
        assert_eq!(err_alerts2[0].0, *live_id);
        assert_eq!(err_alerts2[0].1.label(), Some(expected_err_label.as_str()));

        // Partial stop emits assertive Role::Alert on the same stable NodeId.
        let outcome_stopped: Result<Receipt, CleanError> = Ok(Receipt {
            stopped: true,
            measured: 1024,
            ..Default::default()
        });
        let u_stopped = run_a11y_panel(&ctx, Vec2::new(400.0, 300.0), 1.0, |ui| {
            what_happened(
                ui,
                0,
                &outcome_stopped,
                "C:",
                true,
                true,
                &mut Clicks::default(),
            );
        });
        let stopped_alerts: Vec<_> = u_stopped
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Alert)
            .collect();
        assert_eq!(stopped_alerts.len(), 1);
        assert_eq!(stopped_alerts[0].0, *live_id);
        assert_eq!(stopped_alerts[0].1.live(), Some(Live::Assertive));
        assert!(stopped_alerts[0].1.is_live_atomic());
        assert_eq!(
            stopped_alerts[0].1.label(),
            Some("Cleaning stopped partway")
        );

        // A normal completion receipt is a plain heading: no alert and no
        // live status (the dock already announces the result).
        let outcome_ok: Result<Receipt, CleanError> = Ok(Receipt {
            stopped: false,
            measured: 1024,
            ..Default::default()
        });
        let u_ok = run_a11y_panel(&ctx, Vec2::new(400.0, 300.0), 1.5, |ui| {
            what_happened(ui, 0, &outcome_ok, "C:", true, true, &mut Clicks::default());
        });
        assert!(!u_ok
            .nodes
            .iter()
            .any(|(_, n)| matches!(n.role(), Role::Alert | Role::Status)));
    }

    #[test]
    fn path_copy_row_keeps_link_role_and_emits_polite_live_status() {
        use egui::accesskit::{Live, Role};

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let sample_path = r"C:\Users\Demo\AppData\Local\Temp\Cache";

        // Initial uncopied state: Role::Link("Copy") + Role::Status with empty label.
        let u0 = run_a11y_panel(&ctx, Vec2::new(600.0, 120.0), 0.0, |ui| {
            path_copy_row(ui, sample_path, false);
        });
        assert!(
            u0.nodes
                .iter()
                .any(|(_, n)| n.role() == Role::Link && n.label() == Some("Copy")),
            "uncopied path_copy_row should expose Role::Link labeled Copy"
        );
        let statuses0: Vec<_> = u0
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Status)
            .collect();
        assert_eq!(statuses0.len(), 1);
        let (status_id, s0) = statuses0[0];
        assert_eq!(s0.live(), Some(Live::Polite));
        assert!(s0.is_live_atomic());
        assert!(
            s0.label().unwrap_or_default().is_empty(),
            "uncopied status node should have empty label, got {:?}",
            s0.label()
        );

        // Copied state: control remains Role::Link, companion Role::Status publishes "Copied".
        let u1 = run_a11y_panel(&ctx, Vec2::new(600.0, 120.0), 0.5, |ui| {
            path_copy_row(ui, sample_path, true);
        });
        assert!(
            u1.nodes
                .iter()
                .any(|(_, n)| n.role() == Role::Link && n.label() == Some("Copied")),
            "copied path_copy_row must keep Role::Link on the Copy control"
        );
        let statuses1: Vec<_> = u1
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Status)
            .collect();
        assert_eq!(statuses1.len(), 1);
        assert_eq!(
            statuses1[0].0, *status_id,
            "path_copy_row status NodeId must stay stable across copied transitions"
        );
        assert_eq!(statuses1[0].1.live(), Some(Live::Polite));
        assert!(statuses1[0].1.is_live_atomic());
        assert_eq!(statuses1[0].1.label(), Some("Copied"));
        assert!(
            ctx.memory(|m| m.focused()).is_none(),
            "copy confirmation must not steal focus"
        );

        // Returning to uncopied clears the status label on the same NodeId.
        let u2 = run_a11y_panel(&ctx, Vec2::new(600.0, 120.0), 3.0, |ui| {
            path_copy_row(ui, sample_path, false);
        });
        let statuses2: Vec<_> = u2
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Status)
            .collect();
        assert_eq!(statuses2.len(), 1);
        assert_eq!(statuses2[0].0, *status_id);
        assert!(statuses2[0].1.label().unwrap_or_default().is_empty());
    }

    #[test]
    fn drive_info_event_updates_network_drive_in_place() {
        let (mut app, tx) = bare_app(KnownDirs::default());
        tx.send(ScanEvent::Drives(vec![Drive {
            root: PathBuf::from(r"Z:\"),
            label: String::new(),
            kind: DriveKind::Network,
            total: 0,
            free: 0,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        }]))
        .unwrap();
        app.drain_events();
        assert_eq!(app.drives.len(), 1);
        assert_eq!(app.drives[0].info.total, 0);
        assert_eq!(app.drives[0].info.free, 0);
        assert!(app.drives[0].info.label.is_empty());

        tx.send(ScanEvent::DriveInfo {
            drive: 0,
            label: "NAS".into(),
            total: 4_000_000_000_000,
            free: 1_500_000_000_000,
        })
        .unwrap();
        app.drain_events();
        assert_eq!(app.drives[0].info.label, "NAS");
        assert_eq!(app.drives[0].info.total, 4_000_000_000_000);
        assert_eq!(app.drives[0].info.free, 1_500_000_000_000);
    }

    #[test]
    fn late_first_pass_recycle_bin_does_not_overwrite_a_cleans_reading() {
        let (mut app, tx) = bare_app(KnownDirs::default());
        let c = Drive {
            root: PathBuf::from(r"C:\"),
            label: "Windows".into(),
            kind: DriveKind::Internal,
            total: 500_000_000_000,
            free: 120_000_000_000,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };
        tx.send(ScanEvent::Drives(vec![c.clone()])).unwrap();
        app.drain_events();

        // A clean finishes first and re-measures the Bin after recycling.
        app.clean_state = CleanState::Running {
            handle: Some(std::thread::spawn(|| CleanResult {
                outcomes: vec![],
                bin: Some(9_000),
                stopped: false,
            })),
            logs: vec![],
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        };
        app.finish_cleaning();
        assert_eq!(app.drives[0].info.recycle_bin, 9_000);

        // The scan's slower first-pass reading, taken before the clean, lands late.
        tx.send(ScanEvent::RecycleBin {
            drive: 0,
            bytes: 1_000,
        })
        .unwrap();
        app.drain_events();
        assert_eq!(app.drives[0].info.recycle_bin, 9_000);

        // A new drive list (Scan again) starts fresh and takes the scan's reading.
        tx.send(ScanEvent::Drives(vec![c])).unwrap();
        tx.send(ScanEvent::RecycleBin {
            drive: 0,
            bytes: 2_000,
        })
        .unwrap();
        app.drain_events();
        assert_eq!(app.drives[0].info.recycle_bin, 2_000);
    }

    #[test]
    fn unscanned_network_drive_shows_truthful_status_instead_of_zero_bytes() {
        let (mut app, _tx) = bare_app(KnownDirs::default());
        app.drives.push(DriveState {
            info: Drive {
                root: PathBuf::from(r"C:\"),
                label: "Windows".into(),
                kind: DriveKind::Internal,
                total: 500_000_000_000,
                free: 120_000_000_000,
                recycle_bin: 0,
                bus: None,
                hotplug: None,
            },
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(1.0),
            denied: vec![],
        });
        app.drives.push(DriveState {
            info: Drive {
                root: PathBuf::from(r"Z:\"),
                label: String::new(),
                kind: DriveKind::Network,
                total: 0,
                free: 0,
                recycle_bin: 0,
                bus: None,
                hotplug: None,
            },
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::NotScanned,
            denied: vec![],
        });

        let row_texts: Vec<String> = painted_text_rects(Vec2::new(300.0, 80.0), |ui| {
            let _ = drive_row(ui, 1, &app.drives[1]);
        })
        .into_iter()
        .map(|(t, _)| t)
        .collect();
        assert!(
            row_texts.iter().any(|t| t == "Not scanned yet"),
            "drive_row should show 'Not scanned yet': {row_texts:?}"
        );
        assert!(
            !row_texts.iter().any(|t| t.contains("free of")),
            "drive_row must not show '0 B free of 0 B': {row_texts:?}"
        );

        app.drive_sel = 1;
        let left_texts: Vec<String> = painted_text_rects(Vec2::new(320.0, 620.0), |ui| {
            let mut clicks = Clicks::default();
            app.left_column(ui, &mut clicks);
        })
        .into_iter()
        .map(|(t, _)| t)
        .collect();
        assert!(
            left_texts.iter().any(|t| t == "Not scanned"),
            "left_column should show 'Not scanned': {left_texts:?}"
        );
        assert!(
            left_texts.iter().any(|t| t == "Z: · Network drive"),
            "left_column should show 'Z: · Network drive': {left_texts:?}"
        );
        assert!(
            !left_texts
                .iter()
                .any(|t| t.contains("0\u{a0}B free") || t.contains("0\u{a0}B capacity")),
            "left_column must not show 0 B free or capacity: {left_texts:?}"
        );

        let narrow_texts: Vec<String> = painted_text_rects(Vec2::new(820.0, 180.0), |ui| {
            let mut clicks = Clicks::default();
            app.narrow_strip(ui, &mut clicks);
        })
        .into_iter()
        .map(|(t, _)| t)
        .collect();
        assert!(
            narrow_texts.iter().any(|t| t == "Not scanned"),
            "narrow_strip should show 'Not scanned': {narrow_texts:?}"
        );
        assert!(
            narrow_texts.iter().any(|t| t == "Z: not scanned"),
            "narrow_strip chip should show 'Z: not scanned': {narrow_texts:?}"
        );
        assert!(
            !narrow_texts.iter().any(|t| t.contains("0\u{a0}B")),
            "narrow_strip must not show 0 B for unscanned network drive: {narrow_texts:?}"
        );
    }

    #[test]
    fn stopped_drive_shows_per_drive_scan_actions_and_rescans_without_clearing_other_drives() {
        let (base, dirs, _ex) = setup("ui-stopped-drive-rescan");
        let (events_tx, events) = std::sync::mpsc::channel();
        let (commands, commands_rx) = std::sync::mpsc::channel();
        let scan = Scan {
            events,
            commands,
            cancel: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Progress::default()),
        };
        let mut app = MopperApp::with(scan, dirs);
        let mut d0 = test_drive(Path::new(r"C:\"));
        d0.label = "System".into();
        let mut d1 = test_drive(Path::new(r"D:\"));
        d1.label = "Data".into();
        events_tx.send(ScanEvent::Drives(vec![d0, d1])).unwrap();
        app.drain_events();

        // Simulate C: finished and D: stopped partway with an empty tree.
        app.drives[0].status = DriveStatus::Done(2.0);
        app.drives[0].tree = DirNode {
            name: r"C:\".into(),
            bytes: 10 << 30,
            files: 500,
            children: vec![DirNode {
                name: "Users".into(),
                bytes: 10 << 30,
                files: 500,
                ..Default::default()
            }],
            ..Default::default()
        };
        app.drives[1].status = DriveStatus::Stopped;
        app.drives[1].tree = DirNode {
            name: r"D:\".into(),
            ..Default::default()
        };
        app.scans_running = 0;
        app.auto_done = false;
        app.scan_stopped = true;
        app.stopping_scan = false;

        // 1. other_drives shows a Scan action for the stopped D: drive.
        app.drive_sel = 0;
        let other_tree = a11y_tree(|ui| app.other_drives(ui, &mut Clicks::default()));
        let other_scan = find_a11y(&other_tree, |n| {
            n.role() == a11y::Role::Button && n.label() == Some("Scan D:")
        });
        assert!(!other_scan.is_disabled());

        // 2. Selecting D: shows Scan D: in narrow_strip_with, drive_prompt_card (via checklist),
        //    and inline next to "Scan stopped" in largest.
        app.drive_sel = 1;
        let narrow_texts = painted(|ui| app.narrow_strip(ui, &mut Clicks::default()));
        assert!(
            narrow_texts.iter().any(|t| t == "Scan D:"),
            "narrow_strip should show Scan D: for stopped drive: {narrow_texts:?}"
        );

        let prompt_tree = a11y_tree(|ui| app.checklist(ui, &mut Clicks::default(), false));
        let prompt_btn = find_a11y(&prompt_tree, |n| {
            n.role() == a11y::Role::Button && n.label() == Some("Scan D:")
        });
        assert!(!prompt_btn.is_disabled());
        assert!(
            !prompt_tree
                .nodes
                .iter()
                .any(|(_, n)| n.role() == a11y::Role::Alert),
            "stopped drive prompt card should not emit an assertive error alert"
        );

        let largest_texts = painted(|ui| app.largest(ui, &app.drives[1], &mut Clicks::default()));
        assert!(
            largest_texts.iter().any(|t| t == "Scan stopped")
                && largest_texts.iter().any(|t| t == "Scan D:"),
            "empty largest panel for stopped drive should show Scan stopped and Scan D:: {largest_texts:?}"
        );

        // 3. Dispatching per-drive Scan on stopped D: sends Command::ScanDrive(1), transitions
        //    D: to Queued, and preserves C:'s completed status and folder tree.
        app.apply(Clicks {
            scan_drive: Some(1),
            ..Default::default()
        });
        assert!(matches!(commands_rx.try_recv(), Ok(Command::ScanDrive(1))));
        assert!(matches!(app.drives[1].status, DriveStatus::Queued));
        assert_eq!(app.scans_running, 1);
        assert!(matches!(app.drives[0].status, DriveStatus::Done(_)));
        assert_eq!(app.drives[0].tree.children.len(), 1);
        assert_eq!(app.drives[0].tree.children[0].name, "Users");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stopped_scan_enables_installed_apps_actions_once_idle() {
        let (base, dirs, _ex) = setup("ui-stopped-apps-ready");
        let (mut app, _tx) = bare_app(dirs);
        app.drives.push(DriveState {
            info: test_drive(Path::new(r"C:\")),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Stopped,
            denied: vec![],
        });
        app.auto_done = false;
        app.scan_stopped = true;
        app.scans_running = 0;
        app.restarting = false;
        app.apps_loaded = true;
        app.apps_open = true;
        let desktop_app = InstalledApp {
            name: "DemoApp".into(),
            publisher: "Acme".into(),
            location: None,
            source: AppSource::Programs,
            removable: true,
            entry: None,
        };
        let store_app = InstalledApp {
            name: "StoreApp".into(),
            publisher: "Contoso".into(),
            location: None,
            source: AppSource::Store,
            removable: true,
            entry: None,
        };
        app.apps_view = vec![
            AppRow::new(desktop_app, Some((50 << 20, false)), &app.dirs, &app.drives),
            AppRow::new(store_app, Some((20 << 20, false)), &app.dirs, &app.drives),
        ];

        let idle_tree = a11y_tree(|ui| app.apps_block(ui, &mut Clicks::default()));
        let uninstall_link = find_a11y(&idle_tree, |n| {
            n.role() == a11y::Role::Button && n.label() == Some("Uninstall DemoApp")
        });
        assert!(!uninstall_link.is_disabled());
        assert_ne!(
            uninstall_link.description(),
            Some("Available once the scan finishes.")
        );
        let store_link = find_a11y(&idle_tree, |n| {
            n.role() == a11y::Role::Button && n.label() == Some("Open Installed apps StoreApp")
        });
        assert!(!store_link.is_disabled());

        // While a per-drive scan is actively running, uninstall links are disabled again.
        app.scans_running = 1;
        let busy_tree = a11y_tree(|ui| app.apps_block(ui, &mut Clicks::default()));
        let busy_uninstall = find_a11y(&busy_tree, |n| {
            n.role() == a11y::Role::Button && n.label() == Some("Uninstall DemoApp")
        });
        assert!(busy_uninstall.is_disabled());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stopped_scan_empty_checklist_groups_never_claim_nothing_found() {
        let (base, dirs, _ex) = setup("ui-stopped-groups");
        let (mut app, _tx) = bare_app(dirs);
        app.drives.push(DriveState {
            info: test_drive(Path::new(r"C:\")),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Stopped,
            denied: vec![],
        });
        app.auto_done = false;
        app.scan_stopped = true;
        app.apps_loaded = true;

        for g in [Group::CachesTemp, Group::Leftovers] {
            let texts = painted(|ui| app.group(ui, g, &mut Clicks::default(), false));
            assert!(
                !texts.iter().any(|t| t == "Nothing found here."),
                "stopped drive group {g:?} must not claim nothing found: {texts:?}"
            );
            assert!(
                texts
                    .iter()
                    .any(|t| t.contains("Scan stopped before finishing C:")),
                "stopped drive group {g:?} should explain scan stopped: {texts:?}"
            );
        }

        // Even if the selected drive finished walking before the overall scan stopped,
        // empty groups must still reflect the stopped scan rather than "Nothing found here.".
        app.drives[0].status = DriveStatus::Done(1.0);
        for g in [Group::CachesTemp, Group::Leftovers] {
            let texts = painted(|ui| app.group(ui, g, &mut Clicks::default(), false));
            assert!(
                !texts.iter().any(|t| t == "Nothing found here."),
                "scan_stopped fallback for {g:?} must not claim nothing found: {texts:?}"
            );
            assert!(
                texts
                    .iter()
                    .any(|t| t.contains("Scan stopped before finishing")),
                "scan_stopped fallback for {g:?} should mention stopped scan: {texts:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stopped_scan_history_block_explains_stopped_scans_are_skipped() {
        let (base, dirs, _ex) = setup("ui-stopped-history");
        let (mut app, _tx) = bare_app(dirs);
        app.history.dir = Some(base.join("Mopper"));
        app.history.state = history::Loaded::On(history::History::new(1_765_000_000));
        app.history.recorded_once = false;
        app.auto_done = false;
        app.scan_stopped = true;

        let texts = painted(|ui| app.history_block(ui, &mut Clicks::default()));
        let joined = texts.join(" ");
        assert!(
            !joined.contains("Mopper adds this scan once it finishes."),
            "stopped scan must not promise history recording: {joined}"
        );
        assert!(
            joined.contains("Stopped scans aren't added to history."),
            "stopped scan history copy should explain stopped scans are skipped: {joined}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn status_phase_maps_stopped_drive_to_distinct_non_zero_phase() {
        let (base, dirs, _ex) = setup("ui-stopped-status-phase");
        let (mut app, _tx) = bare_app(dirs);
        app.drives.push(DriveState {
            info: test_drive(Path::new(r"C:\")),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Queued,
            denied: vec![],
        });
        assert_eq!(app.status_phase(), 0);

        app.drives[0].status = DriveStatus::Scanning(Instant::now());
        assert_eq!(app.status_phase(), 1);

        app.drives[0].status = DriveStatus::Done(1.0);
        assert_eq!(app.status_phase(), 2);

        app.drives[0].status = DriveStatus::NotScanned;
        assert_eq!(app.status_phase(), 3);

        app.drives[0].status = DriveStatus::Failed("denied".into());
        assert_eq!(app.status_phase(), 4);

        app.drives[0].status = DriveStatus::Stopped;
        let stopped_phase = app.status_phase();
        assert_eq!(stopped_phase, 5);
        assert!(!matches!(stopped_phase, 0..=4));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn leftover_recycling_sets_uninstall_busy_and_blocks_escape_and_close() {
        let mut app = uninstall_showcase(Stage::Found {
            rows: vec![5, 6],
            shared: vec![],
            elsewhere: None,
            stopped: false,
        });
        assert!(!app.cleaning_leftovers());
        assert!(!app.uninstall_busy());

        // Unrelated dock clean running on row 0 does not count as cleaning leftovers.
        app.clean_state = CleanState::Running {
            handle: None,
            logs: vec![(0, CleanLog::default())],
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        };
        assert!(!app.cleaning_leftovers());
        assert!(!app.uninstall_busy());

        // Active leftover recycling on row 5 sets both cleaning_leftovers and uninstall_busy.
        app.clean_state = CleanState::Running {
            handle: None,
            logs: vec![(5, CleanLog::default()), (6, CleanLog::default())],
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        };
        assert!(app.cleaning_leftovers());
        assert!(app.uninstall_busy());

        // c.uninstall_close is blocked while leftover recycling is active.
        app.apply(Clicks {
            uninstall_close: true,
            ..Default::default()
        });
        assert!(
            app.uninstall.is_some(),
            "uninstall_close must not hide found_panel during active leftover recycling"
        );

        // Pressing Escape in draw() is also blocked while leftover recycling is active.
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let escape_input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 768.0))),
            events: vec![tooltip_key_event(egui::Key::Escape, egui::Modifiers::NONE)],
            ..Default::default()
        };
        let mut out = ctx.run_ui(escape_input, |ui| app.draw(ui));
        out.textures_delta.clear();
        assert!(
            app.uninstall.is_some(),
            "Escape must not dismiss found_panel during active leftover recycling"
        );

        // Once cleaning finishes, Escape dismisses found_panel again.
        app.clean_state = CleanState::Idle;
        assert!(!app.cleaning_leftovers());
        assert!(!app.uninstall_busy());
        let escape_input2 = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 768.0))),
            events: vec![tooltip_key_event(egui::Key::Escape, egui::Modifiers::NONE)],
            ..Default::default()
        };
        let mut out2 = ctx.run_ui(escape_input2, |ui| app.draw(ui));
        out2.textures_delta.clear();
        assert!(
            app.uninstall.is_none(),
            "Escape should dismiss found_panel once leftover recycling is idle"
        );
    }

    #[test]
    fn active_cleaning_blocks_ask_uninstall_go_uninstall_and_app_row_links() {
        let mut app = uninstall_showcase(Stage::Found {
            rows: vec![5, 6],
            shared: vec![],
            elsewhere: None,
            stopped: false,
        });
        let other_app = InstalledApp {
            name: "Other App".into(),
            publisher: "Other Corp".into(),
            removable: true,
            ..Default::default()
        };
        app.apps_view.push(AppRow::new(
            other_app.clone(),
            Some((50_000_000, false)),
            &app.dirs,
            &app.drives,
        ));
        let other_idx = app.apps_view.len() - 1;

        // 1. Active leftover recycling blocks ask_uninstall and disables other apps' Uninstall link.
        app.clean_state = CleanState::Running {
            handle: None,
            logs: vec![(5, CleanLog::default())],
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        };
        app.ask_uninstall(other_idx);
        assert!(
            matches!(
                app.uninstall.as_ref().map(|j| &j.stage),
                Some(Stage::Found { .. })
            ),
            "ask_uninstall must not overwrite active leftover recycling"
        );

        let ctx = egui::Context::default();
        setup_style(&ctx);
        let run_row = |app: &MopperApp, events: Vec<egui::Event>| {
            let mut clicks = Clicks::default();
            let shapes = run_ui_settled(&ctx, events, |ui| {
                ui.allocate_ui(Vec2::new(720.0, 64.0), |ui| {
                    app.app_row(ui, other_idx, &app.apps_view[other_idx], true, &mut clicks);
                });
            });
            (shapes, clicks)
        };
        run_row(&app, vec![]);
        let (shapes, _) = run_row(
            &app,
            vec![tooltip_key_event(egui::Key::Tab, egui::Modifiers::NONE)],
        );
        assert!(
            shapes_contain_text(&shapes, "Available once leftover recycling finishes."),
            "expected leftover recycling tooltip on disabled Uninstall link"
        );
        let (_, clicks) = run_row(
            &app,
            vec![tooltip_key_event(egui::Key::Enter, egui::Modifiers::NONE)],
        );
        assert!(
            clicks.uninstall_ask.is_none(),
            "disabled Uninstall link must not activate during leftover recycling"
        );

        // 2. Active dock cleaning blocks ask_uninstall, go_uninstall, and shows dock-clean tooltip.
        app.uninstall = None;
        app.clean_state = CleanState::Running {
            handle: None,
            logs: vec![(0, CleanLog::default())],
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        };
        app.ask_uninstall(other_idx);
        assert!(
            app.uninstall.is_none(),
            "ask_uninstall must be blocked while dock cleaning runs"
        );

        let (shapes, _) = run_row(&app, vec![]);
        assert!(
            shapes_contain_text(
                &shapes,
                "Available once the cleaning that's running finishes."
            ),
            "expected dock cleaning tooltip on disabled Uninstall link"
        );

        // Even if Stage::Ask was already open, go_uninstall must not spawn a thread while cleaning.
        app.uninstall = Some(UninstallJob {
            app: other_app,
            stage: Stage::Ask,
        });
        app.go_uninstall();
        assert!(
            matches!(app.uninstall.as_ref().map(|j| &j.stage), Some(Stage::Ask)),
            "go_uninstall must not start an uninstaller while CleanState::Running is active"
        );
    }

    #[test]
    fn finish_cleaning_and_after_stop_mark_found_stage_stopped() {
        let make_app = || {
            uninstall_showcase(Stage::Found {
                rows: vec![5, 6],
                shared: vec![],
                elsewhere: None,
                stopped: false,
            })
        };
        let is_found_stopped = |app: &MopperApp| {
            matches!(
                app.uninstall.as_ref().map(|j| &j.stage),
                Some(Stage::Found { stopped: true, .. })
            )
        };

        // 1. Before-start stop (empty outcomes, result.stopped == true).
        let mut app = make_app();
        app.clean_state = CleanState::Running {
            handle: Some(std::thread::spawn(|| CleanResult {
                outcomes: vec![],
                bin: None,
                stopped: true,
            })),
            logs: vec![(5, CleanLog::default()), (6, CleanLog::default())],
            cancel: Arc::new(AtomicBool::new(true)),
            stopping: true,
        };
        app.finish_cleaning();
        assert!(is_found_stopped(&app), "before-start stop must set stopped");

        // 2. Between-folder stop (row 5 finished cleanly, row 6 unstarted, result.stopped == true).
        let mut app = make_app();
        let mut r5 = Receipt {
            measured: 1000,
            ..Default::default()
        };
        r5.recycled.bytes = 1000;
        r5.recycled.files = 1;
        r5.recycled.count = 1;
        app.clean_state = CleanState::Running {
            handle: Some(std::thread::spawn(move || CleanResult {
                outcomes: vec![(5, Ok(r5))],
                bin: None,
                stopped: true,
            })),
            logs: vec![(5, CleanLog::default()), (6, CleanLog::default())],
            cancel: Arc::new(AtomicBool::new(true)),
            stopping: true,
        };
        app.finish_cleaning();
        assert!(
            is_found_stopped(&app),
            "between-folder stop must set stopped"
        );
        assert!(app.outcome[5].is_some() && app.outcome[6].is_none());

        // 3. Mid-folder stop (Receipt::stopped == true).
        let mut app = make_app();
        let r5_mid = Receipt::stopped_partway(1000, clean::Log::default());
        app.clean_state = CleanState::Running {
            handle: Some(std::thread::spawn(move || CleanResult {
                outcomes: vec![(5, Ok(r5_mid))],
                bin: None,
                stopped: false,
            })),
            logs: vec![(5, CleanLog::default())],
            cancel: Arc::new(AtomicBool::new(true)),
            stopping: true,
        };
        app.finish_cleaning();
        assert!(is_found_stopped(&app), "mid-folder stop must set stopped");

        // 4. Cleaner panic routes through after_stop and sets stopped = true.
        let mut app = make_app();
        app.clean_state = CleanState::Running {
            handle: Some(std::thread::spawn(|| -> CleanResult {
                panic!("simulated cleaner panic");
            })),
            logs: vec![(5, CleanLog::default()), (6, CleanLog::default())],
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        };
        app.finish_cleaning();
        assert!(is_found_stopped(&app), "cleaner panic must set stopped");
        assert!(matches!(
            &app.outcome[5],
            Some(Ok(r)) if r.stopped
        ));

        // 5. Stopped dock clean targeting unrelated row 0 does not mark Stage::Found stopped.
        let mut app = make_app();
        app.clean_state = CleanState::Running {
            handle: Some(std::thread::spawn(|| CleanResult {
                outcomes: vec![],
                bin: None,
                stopped: true,
            })),
            logs: vec![(0, CleanLog::default())],
            cancel: Arc::new(AtomicBool::new(true)),
            stopping: true,
        };
        app.finish_cleaning();
        assert!(
            !is_found_stopped(&app),
            "unrelated dock clean stop must not mark Stage::Found stopped"
        );

        let recycled = |bytes: u64| {
            let mut r = Receipt {
                measured: bytes,
                ..Default::default()
            };
            r.recycled.bytes = bytes;
            r.recycled.files = 1;
            r.recycled.count = 1;
            r
        };

        // 6. Stop lands after the last folder finished: nothing was left, so
        //    the panel must not say "Stopped partway".
        let mut app = make_app();
        let (r5, r6) = (recycled(1000), recycled(2000));
        app.clean_state = CleanState::Running {
            handle: Some(std::thread::spawn(move || CleanResult {
                outcomes: vec![(5, Ok(r5)), (6, Ok(r6))],
                bin: None,
                stopped: true,
            })),
            logs: vec![(5, CleanLog::default()), (6, CleanLog::default())],
            cancel: Arc::new(AtomicBool::new(true)),
            stopping: true,
        };
        app.finish_cleaning();
        assert!(
            !is_found_stopped(&app),
            "a late Stop after every folder finished must not mark stopped"
        );

        // 7. After a stopped run, a later clean of the remaining panel row that
        //    finishes (e.g. started from the dock) clears the stopped mark.
        let mut app = uninstall_showcase(Stage::Found {
            rows: vec![5, 6],
            shared: vec![],
            elsewhere: None,
            stopped: true,
        });
        let r6 = recycled(2000);
        app.clean_state = CleanState::Running {
            handle: Some(std::thread::spawn(move || CleanResult {
                outcomes: vec![(6, Ok(r6))],
                bin: None,
                stopped: false,
            })),
            logs: vec![(6, CleanLog::default())],
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        };
        app.finish_cleaning();
        assert!(
            !is_found_stopped(&app),
            "a finished clean of the panel's rows must clear the stopped mark"
        );

        // 8. A dock run mixing panel row 5 with unrelated row 0: row 5 finished,
        //    Stop landed while row 0 was cleaning. The panel's own rows were all
        //    done, so it must not say "Stopped partway".
        let mut app = make_app();
        let r5 = recycled(1000);
        app.clean_state = CleanState::Running {
            handle: Some(std::thread::spawn(move || CleanResult {
                outcomes: vec![
                    (5, Ok(r5)),
                    (0, Ok(Receipt::stopped_partway(500, clean::Log::default()))),
                ],
                bin: None,
                stopped: true,
            })),
            logs: vec![(5, CleanLog::default()), (0, CleanLog::default())],
            cancel: Arc::new(AtomicBool::new(true)),
            stopping: true,
        };
        app.finish_cleaning();
        assert!(
            !is_found_stopped(&app),
            "a stop inside an unrelated dock finding must not mark the panel stopped"
        );
    }

    #[test]
    fn left_result_and_found_panel_report_stopped_runs_and_inline_recovery() {
        let (mut app, _events) = bare_app(KnownDirs::default());
        let root = PathBuf::from(r"C:\");
        app.drives.push(DriveState {
            info: test_drive(&root),
            tree: DirNode::default(),
            root_files: vec![],
            status: DriveStatus::Done(0.0),
            denied: vec![],
        });
        app.auto_done = true;
        app.scans_running = 0;

        let mut f0 = crate::clean::tests::finding_for(vec![root.join("LeftA")], "leftover");
        f0.group = Group::Leftovers;
        f0.bytes = 5 * 1024 * 1024;
        let mut f1 = crate::clean::tests::finding_for(vec![root.join("LeftB")], "leftover");
        f1.group = Group::Leftovers;
        f1.bytes = 3 * 1024 * 1024;
        let a_sz = amount(f0.bytes);
        let b_sz = amount(f1.bytes);
        let a_sp = sp(&a_sz);
        let b_sp = sp(&b_sz);
        let ab_sp = sp(&amount(f0.bytes + f1.bytes));
        let partial_bytes = 2 * 1024 * 1024;
        let partial_sz = amount(partial_bytes);
        let partial_sp = sp(&partial_sz);
        app.findings = vec![f0, f1];
        app.checked = vec![false, false];
        app.outcome = vec![None, None];
        app.order[Group::Leftovers as usize] = vec![0, 1];

        // 1. Before-start / zero-byte stop (all rows unstarted, stopped = true).
        assert_eq!(
            app.left_result(&[0, 1], true),
            "Stopped before anything was recycled."
        );
        let found_view = |rows: &'static [usize]| FoundView {
            name: "OldApp",
            rows,
            shared: &[],
            elsewhere: None,
            stopped: true,
        };
        let before_start = painted_at(1280.0, |ui| {
            app.found_panel(ui, found_view(&[0, 1]), &mut Clicks::default())
        });
        assert!(
            before_start
                .iter()
                .any(|t| t.contains("Stopped before anything was recycled.")),
            "{before_start:?}"
        );
        assert!(
            !before_start
                .iter()
                .any(|t| t
                    .contains("Nothing was recycled: open the rows under App leftovers for why.")),
            "{before_start:?}"
        );
        assert!(
            before_start
                .iter()
                .any(|t| t.contains(&format!("not started · {a_sp}"))),
            "{before_start:?}"
        );
        assert!(
            before_start
                .iter()
                .any(|t| t.contains(&format!("not started · {b_sp}"))),
            "{before_start:?}"
        );
        assert!(
            before_start
                .iter()
                .any(|t| t == &format!("Recycle remaining {ab_sp}")),
            "{before_start:?}"
        );
        assert!(
            !before_start.iter().any(|t| t == "Open Recycle Bin"),
            "{before_start:?}"
        );
        assert!(
            before_start.iter().any(|t| t == "Close"),
            "{before_start:?}"
        );

        // 2. Mid-folder stop with zero bytes removed on folder 0.
        app.outcome[0] = Some(Ok(Receipt::stopped_partway(
            5 * 1024 * 1024,
            clean::Log::default(),
        )));
        assert_eq!(
            app.left_result(&[0], true),
            "Stopped before anything was recycled."
        );
        let zero_mid = painted_at(1280.0, |ui| {
            app.found_panel(ui, found_view(&[0]), &mut Clicks::default())
        });
        assert!(
            zero_mid
                .iter()
                .any(|t| t.contains("stopped before anything was removed")),
            "{zero_mid:?}"
        );
        assert!(
            !zero_mid
                .iter()
                .any(|t| t
                    .contains("Nothing was recycled: open the rows under App leftovers for why.")),
            "{zero_mid:?}"
        );

        // 3. Mid-folder stop with partial bytes recycled on folder 0 and folder 1 unstarted.
        let mut partial_log = clean::Log::default();
        partial_log.recycled.bytes = partial_bytes;
        partial_log.recycled.files = 2;
        partial_log.recycled.count = 2;
        app.outcome[0] = Some(Ok(Receipt::stopped_partway(5 * 1024 * 1024, partial_log)));
        app.outcome[1] = None;
        assert_eq!(
            app.left_result(&[0, 1], true),
            format!("Stopped partway. Moved {partial_sz} to the Recycle Bin.")
        );
        let mid_panel = painted_at(1280.0, |ui| {
            app.found_panel(ui, found_view(&[0, 1]), &mut Clicks::default())
        });
        assert!(
            mid_panel.iter().any(|t| t.contains(&format!(
                "Stopped partway. Moved {partial_sp} to the Recycle Bin."
            ))),
            "{mid_panel:?}"
        );
        assert!(
            mid_panel
                .iter()
                .any(|t| t.contains(&format!("stopped partway · recycled {partial_sp}"))),
            "{mid_panel:?}"
        );
        assert!(
            mid_panel
                .iter()
                .any(|t| t.contains(&format!("not started · {b_sp}"))),
            "{mid_panel:?}"
        );
        let recycle_rem = format!("Recycle remaining {b_sp}");
        assert!(mid_panel.iter().any(|t| t == &recycle_rem), "{mid_panel:?}");
        assert!(
            mid_panel.iter().any(|t| t == "Open Recycle Bin"),
            "{mid_panel:?}"
        );
        assert!(mid_panel.iter().any(|t| t == "Close"), "{mid_panel:?}");

        let c_recycle = click_text(1280.0, &recycle_rem, |ui, c| {
            app.found_panel(ui, found_view(&[0, 1]), c)
        });
        assert!(c_recycle.uninstall_clean);
        let c_bin = click_text(1280.0, "Open Recycle Bin", |ui, c| {
            app.found_panel(ui, found_view(&[0, 1]), c)
        });
        assert_eq!(c_bin.tool, Some(WinTool::RecycleBin));
        let c_close = click_text(1280.0, "Close", |ui, c| {
            app.found_panel(ui, found_view(&[0, 1]), c)
        });
        assert!(c_close.uninstall_close);

        // 4. Between-folder stop: folder 0 finished cleanly (r.stopped == false), folder 1 unstarted.
        let mut r0_done = Receipt {
            measured: 5 * 1024 * 1024,
            ..Default::default()
        };
        r0_done.recycled.bytes = 5 * 1024 * 1024;
        r0_done.recycled.files = 4;
        r0_done.recycled.count = 4;
        app.outcome[0] = Some(Ok(r0_done));
        app.outcome[1] = None;
        assert_eq!(
            app.left_result(&[0, 1], true),
            format!("Stopped partway. Moved {a_sz} to the Recycle Bin.")
        );
        let between_panel = painted_at(1280.0, |ui| {
            app.found_panel(ui, found_view(&[0, 1]), &mut Clicks::default())
        });
        assert!(
            between_panel.iter().any(|t| t.contains(&format!(
                "Stopped partway. Moved {a_sp} to the Recycle Bin."
            ))),
            "{between_panel:?}"
        );
        assert!(
            between_panel
                .iter()
                .any(|t| t.contains(&format!("recycled {a_sp}"))),
            "{between_panel:?}"
        );
        assert!(
            between_panel
                .iter()
                .any(|t| t.contains(&format!("not started · {b_sp}"))),
            "{between_panel:?}"
        );
        assert!(
            between_panel.iter().any(|t| t == &recycle_rem),
            "{between_panel:?}"
        );
        assert!(
            between_panel.iter().any(|t| t == "Open Recycle Bin"),
            "{between_panel:?}"
        );

        // 5. Starting a new run via clean_left resets Stage::Found::stopped back to false.
        app.uninstall = Some(UninstallJob {
            app: InstalledApp {
                name: "OldApp".into(),
                removable: true,
                ..Default::default()
            },
            stage: Stage::Found {
                rows: vec![0, 1],
                shared: vec![],
                elsewhere: None,
                stopped: true,
            },
        });
        app.clean_left();
        assert!(
            matches!(
                app.uninstall.as_ref().map(|j| &j.stage),
                Some(Stage::Found { stopped: false, .. })
            ),
            "clean_left must reset Stage::Found::stopped to false"
        );
        app.finish_cleaning();
    }
}
