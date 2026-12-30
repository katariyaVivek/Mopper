//! Runs the scan on a background thread and streams results to the UI.
//!
//! Phase order is chosen for time-to-first-result (decision 6A): small targeted
//! cache walks first, then leftovers, then the full drive walk (C: first,
//! other internal drives next, removable/network only on request — 7A).

use crate::leftovers::{self, personal_label, squash, OwnerIndex};
use crate::model::*;
use crate::pace;
use crate::platform::{self, is_within, is_within_norm, norm, KnownDirs};
use crate::rules::{self, RULES};
use crate::walk::{list_dir, Counters, Walker};
use rayon::prelude::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MB: u64 = 1024 * 1024;

pub enum Command {
    ScanDrive(usize),
    /// Re-walk one already-scanned drive and refresh its free space and
    /// Recycle Bin without re-running targeted cache/leftover scans or
    /// clearing other drives.
    RescanDriveTree(usize),
    /// Start over: list the drives and known folders again and scan as at
    /// start. Drives that wait for *Scan* wait again (decision 7).
    Rescan,
    /// Acknowledge a cooperative stop so the scanner clears its pass-cancel
    /// flag and stays ready for `Rescan` or `ScanDrive`.
    Stop,
}

/// Live progress of the drive walk, read by the UI every frame.
#[derive(Default)]
pub struct Progress {
    pub counters: Counters,
    /// Drive index being walked, or usize::MAX.
    pub drive: AtomicUsize,
}

pub struct Scan {
    pub events: Receiver<ScanEvent>,
    pub commands: Sender<Command>,
    /// Cancels the active scan pass (checked by `Walker` and phase boundaries).
    pub cancel: Arc<AtomicBool>,
    /// Exits the scanner thread when Mopper closes.
    pub shutdown: Arc<AtomicBool>,
    pub progress: Arc<Progress>,
}

impl Scan {
    /// Cooperatively stop the active scan pass while keeping the scanner
    /// thread alive for a later `Rescan` or `ScanDrive`. Returns `false` if
    /// the scanner thread has already exited.
    pub fn stop(&self) -> bool {
        self.cancel.store(true, Relaxed);
        self.commands.send(Command::Stop).is_ok()
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        // Closing Mopper stops the scan and exits the scanner thread (decision 5A).
        self.shutdown.store(true, Relaxed);
        self.cancel.store(true, Relaxed);
    }
}

type Repaint = Arc<dyn Fn() + Send + Sync>;

pub(crate) struct Ctx {
    tx: Mutex<Sender<ScanEvent>>,
    repaint: Repaint,
    cancel: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    progress: Arc<Progress>,
    pub(crate) dirs: KnownDirs,
}

impl Ctx {
    fn send(&self, e: ScanEvent) {
        let _ = self.tx.lock().unwrap().send(e);
        (self.repaint)();
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Relaxed) || self.shutdown.load(Relaxed)
    }
    fn shutting_down(&self) -> bool {
        self.shutdown.load(Relaxed)
    }
}

pub fn start(repaint: Repaint) -> Scan {
    let (tx, events) = channel();
    let (commands, cmd_rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let shutdown = Arc::new(AtomicBool::new(false));
    let progress = Arc::new(Progress {
        drive: AtomicUsize::new(usize::MAX),
        ..Default::default()
    });
    let cx = Ctx {
        tx: Mutex::new(tx),
        repaint,
        cancel: cancel.clone(),
        shutdown: shutdown.clone(),
        progress: progress.clone(),
        dirs: KnownDirs::default(),
    };
    std::thread::Builder::new()
        .name("mopper-scan".into())
        .spawn(move || run(cx, cmd_rx))
        .expect("spawn scanner");
    Scan {
        events,
        commands,
        cancel,
        shutdown,
        progress,
    }
}

/// Scan settings. Defaults are the product's; the `MOPPER_*` variables exist
/// only so performance tests can compare settings (docs/performance.md).
pub struct Tuning {
    pub threads: usize,
    pub mode: pace::Mode,
    /// Drive letters to walk, e.g. ["C"]; empty = all internal drives.
    pub drives: Vec<String>,
}

impl Tuning {
    pub fn from_env() -> Self {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let threads = std::env::var("MOPPER_THREADS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&n: &usize| (1..=64).contains(&n));
        let mode = match std::env::var("MOPPER_PRIORITY")
            .unwrap_or_default()
            .to_lowercase()
            .as_str()
        {
            "normal" => pace::Mode::Normal,
            "background" => pace::Mode::Background,
            _ => pace::Mode::Adaptive,
        };
        let drives = std::env::var("MOPPER_DRIVES")
            .map(|v| {
                v.split(',')
                    .map(|d| d.trim().trim_end_matches([':', '\\']).to_uppercase())
                    .filter(|d| !d.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        Tuning {
            threads: threads.unwrap_or((cores / 2).clamp(2, 6)),
            mode,
            drives,
        }
    }
    fn wants(&self, d: &Drive) -> bool {
        if self.drives.is_empty() {
            return true;
        }
        let root = d.root.display().to_string().to_uppercase();
        self.drives
            .iter()
            .any(|l| root.trim_end_matches(['\\', '/', ':']) == l)
    }
}

fn run(cx: Ctx, commands: Receiver<Command>) {
    serve(cx, commands, platform::drives, KnownDirs::from_env);
}

/// Scans, then does what the window asks until Mopper closes. `list_drives`
/// and `known` are read afresh for every scan, the first and each *Scan
/// again*; tests pass their own.
pub(crate) fn serve(
    mut cx: Ctx,
    commands: Receiver<Command>,
    list_drives: impl Fn() -> Vec<Drive>,
    known: impl Fn() -> KnownDirs,
) {
    let tune = Tuning::from_env();
    pace::init_thread();
    pace::start_monitor(tune.mode);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(tune.threads)
        .thread_name(|i| format!("mopper-walk-{i}"))
        .start_handler(|_| pace::init_thread())
        .build()
        .expect("thread pool");

    let (mut drives, mut all_dirs) = first_pass(&mut cx, &pool, &tune, list_drives(), known());
    // Removable and network drives are scanned only when asked (decision 7A).
    loop {
        if cx.shutting_down() {
            break;
        }
        match commands.recv_timeout(Duration::from_millis(250)) {
            Ok(Command::ScanDrive(i)) => {
                if cx.cancelled() {
                    cx.send(ScanEvent::DriveScanStopped { drive: i });
                    continue;
                }
                if let Some(d) = drives.get(i) {
                    pace::set_active(true);
                    pool.install(|| opted_in(&mut cx, &all_dirs, i, d));
                    pace::set_active(false);
                }
                // Sent even for a drive that isn't listed, so the window
                // never waits for a scan that won't happen.
                if cx.cancelled() {
                    cx.send(ScanEvent::DriveScanStopped { drive: i });
                } else {
                    cx.send(ScanEvent::DriveScanDone { drive: i });
                }
            }
            Ok(Command::RescanDriveTree(i)) => {
                if cx.cancelled() {
                    cx.send(ScanEvent::DriveScanStopped { drive: i });
                    continue;
                }
                if let Some(d) = drives.get(i) {
                    pace::set_active(true);
                    pool.install(|| rescan_drive_tree(&cx, i, d));
                    pace::set_active(false);
                }
                if cx.cancelled() {
                    cx.send(ScanEvent::DriveScanStopped { drive: i });
                } else {
                    cx.send(ScanEvent::DriveScanDone { drive: i });
                }
            }
            Ok(Command::Rescan) => {
                cx.cancel.store(false, Relaxed);
                // Everything sent before this belongs to the last scan.
                cx.send(ScanEvent::Restarted);
                (drives, all_dirs) = first_pass(&mut cx, &pool, &tune, list_drives(), known());
            }
            Ok(Command::Stop) => {
                cx.cancel.store(false, Relaxed);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// What every scan does without being asked: caches and leftovers in the
/// known folders on internal drives, then each internal drive. Returns the
/// drives and all known folders, for drives the user opts in to later.
fn first_pass(
    cx: &mut Ctx,
    pool: &rayon::ThreadPool,
    tune: &Tuning,
    drives: Vec<Drive>,
    known: KnownDirs,
) -> (Vec<Drive>, KnownDirs) {
    first_pass_with(cx, pool, tune, drives, known, &platform::recycle_bin)
}

fn first_pass_with(
    cx: &mut Ctx,
    pool: &rayon::ThreadPool,
    tune: &Tuning,
    drives: Vec<Drive>,
    known: KnownDirs,
    measure_bin: &(impl Fn(&Path) -> u64 + Sync),
) -> (Vec<Drive>, KnownDirs) {
    cx.dirs = known;
    cx.send(ScanEvent::KnownDirs(Box::new(cx.dirs.clone())));
    cx.send(ScanEvent::Drives(drives.clone()));
    // Known folders on a USB or network drive, or on a \\server\share
    // path, are not read until the user opts in to that drive (decision 7).
    let all_dirs = before_consent(cx, &drives);

    let cx: &Ctx = cx;
    pace::set_active(true);
    pool.install(|| {
        rayon::scope(|s| {
            if !cx.cancelled() {
                for (i, d) in drives.iter().enumerate() {
                    if d.kind == DriveKind::Internal {
                        s.spawn(move |_| {
                            if !cx.cancelled() {
                                let bytes = measure_bin(&d.root);
                                if !cx.cancelled() {
                                    cx.send(ScanEvent::RecycleBin { drive: i, bytes });
                                }
                            }
                        });
                    }
                }
            }
            if !cx.cancelled() {
                targeted(cx);
            }
            if !cx.cancelled() {
                for (i, d) in drives.iter().enumerate() {
                    if d.kind == DriveKind::Internal && tune.wants(d) && !cx.cancelled() {
                        walk_drive(cx, i, d);
                    }
                }
            }
        });
        pace::set_active(false);
        if cx.cancelled() {
            cx.send(ScanEvent::Stopped);
        } else {
            cx.send(ScanEvent::Done);
        }
    });
    (drives, all_dirs)
}

/// Narrow the known folders to internal drives and return the full set.
/// Folders on no listed drive can never be opted in to, so the user is told
/// they aren't read rather than left to wonder (no folder is opened here).
pub(crate) fn before_consent(cx: &mut Ctx, drives: &[Drive]) -> KnownDirs {
    let internal: Vec<PathBuf> = drives
        .iter()
        .filter(|d| d.kind == DriveKind::Internal)
        .map(|d| d.root.clone())
        .collect();
    let all = std::mem::take(&mut cx.dirs);
    cx.dirs = all.only_on(&internal);
    let roots: Vec<PathBuf> = drives.iter().map(|d| d.root.clone()).collect();
    let off = all.outside(&roots);
    if !off.is_empty() {
        cx.send(ScanEvent::Unlisted(off));
    }
    all
}

/// Caches and app leftovers in the known folders `cx.dirs` holds.
fn targeted(cx: &Ctx) {
    targeted_with(
        cx,
        |cx| leftovers::known_apps_cancellable(&cx.dirs, &cx.cancel),
        |cx| leftovers::candidates_cancellable(&cx.dirs, &cx.cancel),
    );
}

fn targeted_with(
    cx: &Ctx,
    discover_apps: impl FnOnce(&Ctx) -> Vec<platform::InstalledApp> + Send,
    discover_candidates: impl FnOnce(&Ctx) -> Vec<leftovers::Candidate> + Send,
) {
    cx.send(ScanEvent::Phase(
        "Looking for caches and temporary files".into(),
    ));
    let prep = caches_fast(cx);
    if cx.cancelled() {
        return;
    }
    // Fast named-file rules have already emitted; overlap app discovery
    // (`known_apps` and `candidates`) with trailing rule expansion, Chromium
    // discovery, and recursive cache walks inside the existing Rayon pool.
    let (claimed, (apps, raw_candidates)) = rayon::join(
        || caches_recursive(cx, prep),
        || {
            if cx.cancelled() {
                return (Vec::new(), Vec::new());
            }
            rayon::join(
                || {
                    if cx.cancelled() {
                        return Vec::new();
                    }
                    let apps = discover_apps(cx);
                    if !cx.cancelled() {
                        cx.send(ScanEvent::InstalledApps(apps.clone()));
                    }
                    apps
                },
                || {
                    if cx.cancelled() {
                        return Vec::new();
                    }
                    discover_candidates(cx)
                },
            )
        },
    );
    if cx.cancelled() {
        return;
    }
    cx.send(ScanEvent::Phase(
        "Comparing app folders with installed programs".into(),
    ));
    app_leftovers_from(cx, &claimed, apps, raw_candidates);
}

/// Everything read on a drive after the user clicks Scan for it: volume
/// details (for mapped network drives whose queries were deferred), its root
/// and tree first, then its Recycle Bin and known folders. A failed root must
/// not publish cache findings that a retry would append again.
fn opted_in(cx: &mut Ctx, all: &KnownDirs, i: usize, d: &Drive) {
    opted_in_with(cx, all, i, d, &platform::drive_volume_info);
}

fn opted_in_with(
    cx: &mut Ctx,
    all: &KnownDirs,
    i: usize,
    d: &Drive,
    volume_info: &impl Fn(&Path) -> Option<(String, u64, u64)>,
) {
    if cx.cancelled() {
        return;
    }
    if d.kind == DriveKind::Network {
        if let Some((label, total, free)) = volume_info(&d.root) {
            if !cx.cancelled() {
                cx.send(ScanEvent::DriveInfo {
                    drive: i,
                    label,
                    total,
                    free,
                });
            }
        }
    }
    if cx.cancelled() || !walk_drive(cx, i, d) {
        return;
    }
    if d.kind != DriveKind::Network {
        let bytes = platform::recycle_bin(&d.root);
        if !cx.cancelled() {
            cx.send(ScanEvent::RecycleBin { drive: i, bytes });
        }
    }
    if cx.cancelled() {
        return;
    }
    let here = all.only_on(std::slice::from_ref(&d.root));
    if !here.is_empty() {
        // Between scans `cx.dirs` holds the known folders on internal drives.
        // The Start menu may be there rather than on this drive: without it,
        // an app known only by its shortcut would drop out of the app list
        // and its data would look like a leftover.
        let internal = std::mem::replace(&mut cx.dirs, here);
        let menus = KnownDirs {
            appdata: cx.dirs.appdata.clone().or(internal.appdata.clone()),
            programdata: cx.dirs.programdata.clone().or(internal.programdata.clone()),
            ..Default::default()
        };
        targeted_with(
            cx,
            |cx| leftovers::known_apps_cancellable(&menus, &cx.cancel),
            |cx| leftovers::candidates_cancellable(&cx.dirs, &cx.cancel),
        );
        cx.dirs = internal;
    }
}

/// Re-walks one already-scanned drive and refreshes its free space and Recycle
/// Bin without re-running targeted cache/leftover scans (so existing checklist
/// rows are never duplicated).
fn rescan_drive_tree(cx: &Ctx, i: usize, d: &Drive) {
    rescan_drive_tree_with(cx, i, d, &platform::free_space, &platform::recycle_bin);
}

fn rescan_drive_tree_with(
    cx: &Ctx,
    i: usize,
    d: &Drive,
    measure_free: &impl Fn(&Path) -> Option<u64>,
    measure_bin: &impl Fn(&Path) -> u64,
) {
    if cx.cancelled() || !walk_drive(cx, i, d) {
        return;
    }
    let free = measure_free(&d.root);
    let recycle_bin = (d.kind != DriveKind::Network).then(|| measure_bin(&d.root));
    if !cx.cancelled() {
        if let Some(free) = free {
            cx.send(ScanEvent::DriveSpace {
                drive: i,
                free,
                recycle_bin,
            });
        } else if let Some(bytes) = recycle_bin {
            cx.send(ScanEvent::RecycleBin { drive: i, bytes });
        }
    }
}

pub(crate) struct Sized {
    pub(crate) bytes: u64,
    pub(crate) files: u64,
    newest: u64,
    inside: Vec<(String, u64)>,
    /// Bytes of each input path, in the same order, so overlapping findings
    /// can subtract exactly what was counted here.
    per_path: Vec<u64>,
    /// Bytes left out because the files are newer than the rule's age limit.
    too_new: u64,
    /// Every file counted, by name and size (named-file scopes only).
    pub(crate) seen: Vec<(String, u64)>,
    /// Folders that couldn't be listed (so `bytes` is a lower bound).
    pub(crate) unreadable: u32,
    /// Of those, the ones refused outright (access denied).
    pub(crate) denied: Vec<PathBuf>,
}

/// How a cache rule measures its folders.
#[derive(Clone, Copy)]
struct Measure {
    preselect: bool,
    rebuilt: bool,
    scope: Scope,
}

const WHOLE_FOLDER: Measure = Measure {
    preselect: true,
    rebuilt: true,
    scope: Scope {
        min_age_days: 0,
        only_files: &[],
    },
};

/// Unix timestamp cutoff for `scope` anchored to `measured_at`.
/// Never returns `0` when `scope.min_age_days > 0`, because `rules::covers`
/// treats `0` as "no age limit".
fn anchored_cutoff(scope: Scope, measured_at: u64) -> u64 {
    if scope.min_age_days == 0 {
        0
    } else {
        scope.cutoff_at(measured_at).max(1)
    }
}

/// Count only the named files directly inside each folder (e.g. Explorer's
/// thumbcache_*.db), never the rest of the folder.
pub(crate) fn size_files(paths: &[PathBuf], scope: Scope, measured_at: u64) -> Sized {
    let mut s = Sized {
        bytes: 0,
        files: 0,
        newest: 0,
        inside: Vec::new(),
        per_path: Vec::new(),
        too_new: 0,
        seen: Vec::new(),
        unreadable: 0,
        denied: Vec::new(),
    };
    let cutoff = anchored_cutoff(scope, measured_at);
    for p in paths {
        let mut here = 0;
        let listed = list_dir(p, &mut |e| {
            if !e.is_dir
                && !e.is_link
                && e.with_name(|name| {
                    rules::covers(scope.only_files, cutoff, name, e.mtime, e.ctime)
                })
            {
                here += e.size;
                s.files += 1;
                s.newest = s.newest.max(e.mtime);
                let name = e.name_to_string();
                s.seen.push((name.clone(), e.size));
                s.inside.push((name, e.size));
            }
        });
        if listed.is_err() {
            s.unreadable += 1;
        }
        s.bytes += here;
        s.per_path.push(here);
    }
    s.inside.sort_by_key(|a| std::cmp::Reverse(a.1));
    s.inside.truncate(6);
    s
}

/// Size a set of folders in parallel and summarise what's inside.
fn size_paths(cx: &Ctx, paths: &[PathBuf], m: Measure, measured_at: u64) -> Sized {
    measure_paths_at(paths, m.scope, measured_at, &cx.cancel)
}

/// Maximum `DirNode` child depth needed by `measure_paths`: depth 1 for
/// single-path rules (to list top-level subfolders in `inside`) and depth 0
/// otherwise (where `inside` lists only the root paths).
fn measure_paths_max_depth(path_count: usize) -> usize {
    if path_count == 1 {
        1
    } else {
        0
    }
}

/// How the scan measures a rule's folders: only the named files directly
/// inside (`only_files`), or everything below, within the rule's age limit.
/// Cleanup's tests measure with this same function.
#[cfg(test)]
pub(crate) fn measure_paths(
    paths: &[PathBuf],
    scope: Scope,
    cancel: &std::sync::atomic::AtomicBool,
) -> Sized {
    measure_paths_at(paths, scope, now_unix(), cancel)
}

/// Like [`measure_paths`], anchored to an explicit `measured_at` timestamp so
/// the scan's age cutoff matches the `Finding::measured_at` it records.
pub(crate) fn measure_paths_at(
    paths: &[PathBuf],
    scope: Scope,
    measured_at: u64,
    cancel: &std::sync::atomic::AtomicBool,
) -> Sized {
    if !scope.only_files.is_empty() {
        return size_files(paths, scope, measured_at);
    }
    let scratch = Counters::default();
    let denied = Mutex::new(Vec::new());
    let w = Walker {
        cancel,
        counters: &scratch,
        keep_min: MB,
        max_depth: measure_paths_max_depth(paths.len()),
        older_than: anchored_cutoff(scope, measured_at),
        denied: Some(&denied),
    };
    let nodes: Vec<DirNode> = paths
        .par_iter()
        .map(|p| w.walk(p, short_label(p)))
        .collect();
    let mut inside: Vec<(String, u64)> = if nodes.len() == 1 {
        let n = &nodes[0];
        let mut v: Vec<_> = n
            .children
            .iter()
            .map(|c| (c.name.clone(), c.bytes))
            .collect();
        if n.other_bytes > 0 {
            v.push(("Files and small folders".into(), n.other_bytes));
        }
        v
    } else {
        nodes.iter().map(|n| (n.name.clone(), n.bytes)).collect()
    };
    inside.sort_by_key(|a| std::cmp::Reverse(a.1));
    Sized {
        bytes: nodes.iter().map(|n| n.bytes).sum(),
        files: nodes.iter().map(|n| n.files).sum(),
        newest: nodes.iter().map(|n| n.newest).max().unwrap_or(0),
        inside,
        per_path: nodes.iter().map(|n| n.bytes).collect(),
        too_new: scratch.too_new.load(Relaxed),
        seen: Vec::new(),
        unreadable: nodes.iter().map(|n| n.unreadable).sum(),
        denied: denied.into_inner().unwrap_or_else(|p| p.into_inner()),
    }
}

/// "Default › Cache" — enough of the path to tell sibling folders apart.
fn short_label(p: &Path) -> String {
    let c = platform::comps(p);
    let n = c.len();
    if n >= 2 {
        format!("{} › {}", c[n - 2], c[n - 1])
    } else {
        c.join("")
    }
}

/// What a cache finding is, apart from its paths and sizes.
struct Kind {
    title: String,
    app: String,
    consequence: String,
    evidence: Vec<String>,
    rule: Option<&'static str>,
    confidence: Confidence,
    action: Action,
    m: Measure,
}

/// Cache paths already measured: (path, bytes counted for it, has a row).
/// Paths under 1 MB in total get no row of their own.
type Claimed = Vec<(PathBuf, u64, bool)>;

struct CacheTask {
    paths: Vec<PathBuf>,
    kind: Kind,
}

fn reserve_task(
    reserved: &mut Vec<String>,
    tasks: &mut Vec<CacheTask>,
    paths: Vec<PathBuf>,
    kind: Kind,
) {
    let mut kept = Vec::new();
    let mut kept_norm = Vec::new();
    for p in paths {
        let n = norm(&p);
        if !reserved
            .iter()
            .any(|c| is_within_norm(&n, c) || is_within_norm(c, &n))
        {
            kept.push(p);
            kept_norm.push(n);
        }
    }
    if kept.is_empty() {
        return;
    }
    reserved.extend(kept_norm);
    tasks.push(CacheTask { paths: kept, kind });
}

fn reserve_rule(
    r: &rules::Rule,
    dirs: &KnownDirs,
    reserved: &mut Vec<String>,
    tasks: &mut Vec<CacheTask>,
) {
    let paths: Vec<PathBuf> = r
        .patterns
        .iter()
        .flat_map(|p| rules::expand(p, dirs))
        .collect();
    let m = Measure {
        preselect: r.preselect,
        rebuilt: r.rebuilt,
        scope: Scope {
            min_age_days: r.min_age_days,
            only_files: r.only_files,
        },
    };
    let k = Kind {
        title: r.title.into(),
        app: r.app.into(),
        consequence: r.consequence.into(),
        evidence: vec![r.evidence.into()],
        rule: Some(r.id),
        confidence: Confidence::Verified,
        // Decision 10: rebuilt data is deleted, everything else recycled.
        action: r.action(),
        m,
    };
    reserve_task(reserved, tasks, paths, k);
}

struct CachePrep {
    reserved: Vec<String>,
    recursive: Vec<CacheTask>,
    fast_end: usize,
    claimed: Claimed,
}

fn run_cache_tasks(cx: &Ctx, tasks: Vec<CacheTask>) -> Claimed {
    tasks
        .into_par_iter()
        .flat_map_iter(|task| {
            if cx.cancelled() {
                return Vec::new();
            }
            let measured_at = now_unix();
            let s = size_paths(cx, &task.paths, task.kind.m, measured_at);
            if cx.cancelled() {
                return Vec::new();
            }
            // Record each path with exactly the bytes counted for it, so a
            // leftover folder around it can subtract them (no double counting).
            let listed = s.bytes >= MB;
            let claimed: Claimed = task
                .paths
                .iter()
                .cloned()
                .zip(s.per_path.iter().copied())
                .map(|(p, b)| (p, b, listed))
                .collect();
            if listed {
                let k = task.kind;
                let mut evidence = k.evidence;
                if k.m.scope.min_age_days > 0 && s.too_new > 0 {
                    evidence.push(format!(
                        "Files changed in the last {} days are left alone: {} of them right now.",
                        k.m.scope.min_age_days,
                        amount(s.too_new)
                    ));
                }
                cx.send(ScanEvent::Finding(Box::new(Finding {
                    group: Group::CachesTemp,
                    title: k.title,
                    app: k.app,
                    paths: task.paths,
                    bytes: s.bytes,
                    files: s.files,
                    newest: s.newest,
                    confidence: k.confidence,
                    action: k.action,
                    consequence: k.consequence,
                    evidence,
                    personal: vec![],
                    inside: s.inside,
                    preselect: k.m.preselect,
                    rebuilt: k.m.rebuilt,
                    rule: k.rule,
                    scope: k.m.scope,
                    seen: s.seen,
                    measured_at,
                    unreadable: s.unreadable,
                    exclude: vec![],
                    denied: s.denied,
                    left_by: None,
                })));
            }
            claimed
        })
        .collect()
}

fn caches_fast(cx: &Ctx) -> CachePrep {
    let mut reserved: Vec<String> = Vec::new();
    let mut tasks: Vec<CacheTask> = Vec::new();

    // Rules without patterns only authorise cleanup of findings made below.
    // Expand and reserve RULES in canonical order only up through the last
    // fast (`only_files`) rule first so earlier rules keep strict ownership
    // over overlapping subdirectories while wildcard rules later in RULES
    // don't block the first finding.
    let fast_end = RULES
        .iter()
        .rposition(|r| !r.patterns.is_empty() && !r.only_files.is_empty())
        .map_or(0, |i| i + 1);
    for r in RULES[..fast_end].iter().filter(|r| !r.patterns.is_empty()) {
        if cx.cancelled() {
            return CachePrep {
                reserved,
                recursive: Vec::new(),
                fast_end,
                claimed: Vec::new(),
            };
        }
        reserve_rule(r, &cx.dirs, &mut reserved, &mut tasks);
    }

    // A sorted parallel iterator can still finish out of order. Complete
    // the cheap named-file checks before expanding trailing wildcard rules,
    // starting Chromium discovery, or running recursive walks so the first
    // finding appears immediately.
    let (fast, recursive): (Vec<_>, Vec<_>) = tasks
        .into_iter()
        .partition(|t| !t.kind.m.scope.only_files.is_empty());
    let claimed = run_cache_tasks(cx, fast);
    CachePrep {
        reserved,
        recursive,
        fast_end,
        claimed,
    }
}

fn caches_recursive(cx: &Ctx, mut prep: CachePrep) -> Claimed {
    if cx.cancelled() {
        return prep.claimed;
    }

    for r in RULES[prep.fast_end..]
        .iter()
        .filter(|r| !r.patterns.is_empty())
    {
        if cx.cancelled() {
            return prep.claimed;
        }
        reserve_rule(r, &cx.dirs, &mut prep.reserved, &mut prep.recursive);
    }

    for c in rules::find_chromium_caches_cancellable(&cx.dirs, &cx.cancel) {
        if cx.cancelled() {
            return prep.claimed;
        }
        let names: Vec<String> = {
            let mut v: Vec<String> = c
                .dirs
                .iter()
                .filter_map(|d| platform::comps(d).last().cloned())
                .collect();
            v.sort();
            v.dedup();
            v
        };
        let consequence = format!(
            "{} rebuilds these caches as you use it. Pages and screens may load a little slower at first. Only cache folders are counted; Chromium-based apps keep sign-ins, cookies and settings in other folders, so you should stay signed in.",
            c.app
        );
        let mut evidence = vec![
            format!("Found {} cache folder{} ({}) arranged the way Chromium-based apps — browsers and apps built on Electron — store data they can rebuild.",
                c.dirs.len(), if c.dirs.len() == 1 { "" } else { "s" }, names.join(", ")),
            "Chromium recreates these folders automatically when they are missing.".into(),
        ];
        // Only the layout says this is Chromium for apps Mopper doesn't know:
        // never pre-selected, not promised to be rebuilt, and recycled rather
        // than deleted (decision 24).
        let rule = if c.known {
            "chromium"
        } else {
            "chromium-layout"
        };
        let (confidence, m) = if c.known {
            (Confidence::Verified, WHOLE_FOLDER)
        } else {
            evidence.push(format!("Mopper doesn't know {} by name, so it can't confirm the app rebuilds these. It would send them to the Recycle Bin.", c.app));
            (
                Confidence::Possible,
                Measure {
                    preselect: false,
                    rebuilt: false,
                    ..WHOLE_FOLDER
                },
            )
        };
        let action = rules::by_id(rule).map_or(Action::Recycle, |r| r.action());
        let k = Kind {
            title: format!("{} cache", c.app),
            app: c.app,
            consequence,
            evidence,
            rule: Some(rule),
            confidence,
            action,
            m,
        };
        reserve_task(&mut prep.reserved, &mut prep.recursive, c.dirs, k);
    }
    if cx.cancelled() {
        return prep.claimed;
    }

    prep.claimed.extend(run_cache_tasks(cx, prep.recursive));
    prep.claimed
}

#[cfg(test)]
fn caches(cx: &Ctx) -> Claimed {
    let prep = caches_fast(cx);
    caches_recursive(cx, prep)
}

#[cfg(test)]
fn app_leftovers(cx: &Ctx, claimed: &[(PathBuf, u64, bool)]) {
    let apps = leftovers::known_apps(&cx.dirs);
    cx.send(ScanEvent::InstalledApps(apps.clone()));
    let raw_candidates = leftovers::candidates(&cx.dirs);
    app_leftovers_from(cx, claimed, apps, raw_candidates);
}

fn app_leftovers_from(
    cx: &Ctx,
    claimed: &[(PathBuf, u64, bool)],
    apps: Vec<platform::InstalledApp>,
    raw_candidates: Vec<leftovers::Candidate>,
) {
    let index = OwnerIndex::with_dirs(&apps, &cx.dirs);
    let candidates: Vec<_> = raw_candidates
        .into_iter()
        .filter(|c| squash(&c.name).len() >= 3 && index.owner(&c.path, &c.name).is_none())
        .collect();
    // Only caches with a row of their own are taken out; a cache too small
    // for a row stays counted in the leftover, so its bytes don't vanish.
    // Cleaning the leftover leaves those caches to their own rows.
    let listed: Vec<(PathBuf, Option<u64>)> = claimed
        .iter()
        .filter(|x| x.2)
        .map(|(p, b, _)| (p.clone(), Some(*b)))
        .collect();
    candidates.par_iter().for_each(|c| {
        if cx.cancelled() {
            return;
        }
        if let Some(f) = leftover_finding(c, &apps, &listed, &cx.dirs, &cx.cancel, MB) {
            if !cx.cancelled() {
                cx.send(ScanEvent::Finding(Box::new(f)));
            }
        }
    });
}

/// A leftover finding for one candidate folder, measured now, exactly as
/// the scan makes them (also used after an uninstall, decision 27).
/// `listed_caches`: cache folders that have a row of their own, with the
/// bytes that row counted for each (None: what is in the folder now); those
/// inside are taken out of this one and left to their rows. None when what
/// is left is under `min_bytes` (and never for an empty folder).
pub(crate) fn leftover_finding(
    c: &leftovers::Candidate,
    apps: &[platform::InstalledApp],
    listed_caches: &[(PathBuf, Option<u64>)],
    dirs: &KnownDirs,
    cancel: &AtomicBool,
    min_bytes: u64,
) -> Option<Finding> {
    let program_dirs = [
        &dirs.program_files,
        &dirs.program_files_x86,
        &dirs.local_appdata.as_ref().map(|l| l.join("Programs")),
    ];
    let scratch = Counters::default();
    let denied = Mutex::new(Vec::new());
    let inside: Vec<&(PathBuf, Option<u64>)> = listed_caches
        .iter()
        .filter(|(p, _)| is_within(p, &c.path))
        .collect();
    let skip: HashSet<String> = inside.iter().map(|(p, _)| norm(p)).collect();
    let w = Walker {
        cancel,
        counters: &scratch,
        keep_min: 1,
        max_depth: 4,
        older_than: 0,
        denied: Some(&denied),
    };
    let measured_at = now_unix();
    let tree = w.walk_excluding(&c.path, c.name.clone(), &skip);
    let bytes = tree.bytes;
    if bytes < min_bytes.max(1) {
        return None;
    }
    let mut measured_caches = 0u64;
    let mut some_skip = HashSet::new();
    for (p, b) in &inside {
        if let Some(b) = b {
            measured_caches = measured_caches.saturating_add(*b);
            some_skip.insert(norm(p));
        }
    }
    let mut unmeasured_caches = 0u64;
    let mut seen_unmeasured = HashSet::new();
    let cache_walker = Walker {
        cancel,
        counters: &scratch,
        keep_min: u64::MAX,
        max_depth: 0,
        older_than: 0,
        denied: None,
    };
    for (p, b) in &inside {
        if b.is_some() {
            continue;
        }
        let n = norm(p);
        if some_skip.contains(&n)
            || !seen_unmeasured.insert(n.clone())
            || skip
                .iter()
                .any(|other| other != &n && platform::is_within_norm(&n, other))
        {
            continue;
        }
        let cache_node = cache_walker.walk_excluding(p, String::new(), &some_skip);
        unmeasured_caches = unmeasured_caches.saturating_add(cache_node.bytes);
    }
    let in_caches = measured_caches.saturating_add(unmeasured_caches);
    let mut personal = Vec::new();
    find_personal(&tree, &c.path, 0, &mut personal);

    let mut evidence = vec![
        format!("“{}” matched none of the {}.", c.name, leftovers::compared_with(apps)),
        "Portable apps, which run without being installed, aren't listed anywhere, so Mopper can't rule them out.".into(),
        format!("Found in {}.", c.place),
    ];
    if in_caches > 0 {
        evidence.push(format!(
            "{} of cache inside it is listed under Caches & temporary files instead.",
            amount(in_caches)
        ));
    }
    let is_program = program_dirs
        .iter()
        .any(|p| p.as_ref().is_some_and(|p| is_within(&c.path, p)));
    let consequence = if is_program {
        "If this app is really gone, nothing needs this folder. If it's a portable app or was installed without a setup program, it will stop working. Mopper would send it to the Recycle Bin, so you can restore it."
    } else {
        "If the app is gone for good, nothing will miss this folder. If you reinstall the app later, it starts with default settings. Mopper would send it to the Recycle Bin, so you can restore it."
    };
    let mut inside_names: Vec<(String, u64)> = tree
        .children
        .iter()
        .map(|n| (n.name.clone(), n.bytes))
        .collect();
    if tree.other_bytes > 0 {
        inside_names.push(("Files".into(), tree.other_bytes));
    }
    inside_names.sort_by_key(|a| std::cmp::Reverse(a.1));
    inside_names.truncate(6);
    Some(Finding {
        group: Group::Leftovers,
        title: c.name.clone(),
        app: format!("In {}", c.place),
        paths: vec![c.path.clone()],
        bytes,
        files: tree.files,
        newest: tree.newest,
        confidence: Confidence::Possible,
        action: Action::Recycle,
        consequence: consequence.into(),
        evidence,
        personal,
        inside: inside_names,
        preselect: false,
        rebuilt: false,
        rule: Some("leftover"),
        scope: Scope::default(),
        seen: vec![],
        measured_at,
        unreadable: tree.unreadable,
        exclude: inside.iter().map(|x| x.0.clone()).collect(),
        denied: denied.into_inner().unwrap_or_else(|p| p.into_inner()),
        left_by: None,
    })
}

fn find_personal(node: &DirNode, path: &Path, depth: u32, out: &mut Vec<PersonalData>) {
    if depth > 3 {
        return;
    }
    for c in &node.children {
        let p = path.join(&c.name);
        if let Some(label) = personal_label(&c.name) {
            if c.bytes > 0 {
                out.push(PersonalData {
                    label: label.into(),
                    path: p,
                    bytes: c.bytes,
                });
            }
        } else {
            find_personal(c, &p, depth + 1, out);
        }
    }
}

fn walk_drive(cx: &Ctx, i: usize, d: &Drive) -> bool {
    if cx.cancelled() {
        return false;
    }
    let started = Instant::now();
    let pr = &cx.progress;
    for c in [
        &pr.counters.files,
        &pr.counters.dirs,
        &pr.counters.bytes,
        &pr.counters.denied,
    ] {
        c.store(0, Relaxed);
    }
    pr.drive.store(i, Relaxed);
    cx.send(ScanEvent::Phase(format!("Scanning {}", d.root.display())));

    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut root_bytes = 0;
    let res = list_dir(&d.root, &mut |e| {
        if e.is_dir {
            if !e.is_link {
                dirs.push(e.name_to_string());
            }
        } else {
            root_bytes += e.size;
            files.push((e.name_to_string(), e.size));
        }
    });
    if let Err(err) = res {
        pr.drive.store(usize::MAX, Relaxed);
        if !cx.cancelled() {
            cx.send(ScanEvent::DriveFailed {
                drive: i,
                reason: drive_error_reason(&err),
            });
        }
        return false;
    }
    files.sort_by_key(|a| std::cmp::Reverse(a.1));
    pr.counters.bytes.fetch_add(root_bytes, Relaxed);
    cx.send(ScanEvent::DriveRootFiles {
        drive: i,
        files,
        bytes: root_bytes,
    });

    let denied = Mutex::new(Vec::new());
    let w = Walker {
        cancel: &cx.cancel,
        counters: &pr.counters,
        keep_min: MB,
        max_depth: usize::MAX,
        older_than: 0,
        denied: Some(&denied),
    };
    dirs.par_iter().for_each(|name| {
        let node = w.walk(&d.root.join(name), name.clone());
        if !cx.cancelled() {
            cx.send(ScanEvent::DriveChild { drive: i, node });
        }
    });
    pr.drive.store(usize::MAX, Relaxed);
    if !cx.cancelled() {
        let c = &pr.counters;
        cx.send(ScanEvent::DriveDone {
            drive: i,
            seconds: started.elapsed().as_secs_f32(),
            files: c.files.load(Relaxed),
            dirs: c.dirs.load(Relaxed),
            bytes: c.bytes.load(Relaxed),
            unreadable: c.denied.load(Relaxed),
            denied: denied.into_inner().unwrap_or_else(|p| p.into_inner()),
        });
    }
    !cx.cancelled()
}

/// Plain-English reason why a drive root couldn't be read (decision 8).
fn drive_error_reason(err: &std::io::Error) -> crate::errors::UserError {
    crate::errors::classify_io_error(err, crate::errors::IoContext::DriveRead)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    pub(crate) fn ctx(dirs: KnownDirs) -> (Ctx, Receiver<ScanEvent>) {
        let (tx, rx) = channel();
        let cx = Ctx {
            tx: Mutex::new(tx),
            repaint: Arc::new(|| {}),
            cancel: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Progress::default()),
            dirs,
        };
        (cx, rx)
    }

    /// A cache too small for its own row (< 1 MB) inside an app leftover:
    /// its bytes must show up somewhere, in the leftover.
    #[test]
    fn small_cache_bytes_stay_with_their_leftover() {
        let base = std::env::temp_dir().join(format!("mopper-small-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let app = base.join("Local").join("ZzqFixtureApp");
        for (dir, len) in [
            ("GPUCache", 10 * 1024),
            ("Cache", 500 * 1024),
            ("Data", 2 * 1024 * 1024),
        ] {
            fs::create_dir_all(app.join(dir)).unwrap();
            fs::write(app.join(dir).join("f.bin"), vec![0u8; len]).unwrap();
        }
        let (cx, rx) = ctx(KnownDirs {
            local_appdata: Some(base.join("Local")),
            ..Default::default()
        });
        let claimed = caches(&cx);
        app_leftovers(&cx, &claimed);
        let rows: Vec<(Group, String, u64)> = rx
            .try_iter()
            .filter_map(|e| match e {
                ScanEvent::Finding(f) if is_within(&f.paths[0], &app) => {
                    Some((f.group, f.title, f.bytes))
                }
                _ => None,
            })
            .collect();
        eprintln!("SMALL CACHE: fixture 10 KB GPUCache + 500 KB Cache + 2 MB Data = 2,619,392 B; rows: {rows:?}");
        fs::remove_dir_all(&base).unwrap();
        let shown: u64 = rows.iter().map(|r| r.2).sum();
        assert_eq!(
            shown, 2_619_392,
            "bytes shown across all rows for this folder"
        );
    }

    /// A real scanner thread, as `start` makes one, but over `drives` and
    /// `dirs` instead of this machine's. Dropping the `Scan` stops it.
    pub(crate) fn serving(
        drives: Vec<Drive>,
        dirs: KnownDirs,
    ) -> (Scan, std::thread::JoinHandle<()>) {
        let (cx, events) = ctx(KnownDirs::default());
        let (commands, cmd_rx) = channel();
        let scan = Scan {
            events,
            commands,
            cancel: cx.cancel.clone(),
            shutdown: cx.shutdown.clone(),
            progress: cx.progress.clone(),
        };
        let h = std::thread::spawn(move || {
            serve(cx, cmd_rx, move || drives.clone(), move || dirs.clone())
        });
        (scan, h)
    }

    /// Events until the next `Done`.
    pub(crate) fn until_done(rx: &Receiver<ScanEvent>) -> Vec<ScanEvent> {
        let start = Instant::now();
        let mut v = Vec::new();
        loop {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "no Done after {:?}",
                summary(&v)
            );
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(ScanEvent::Done) => return v,
                Ok(e) => v.push(e),
                Err(_) => {}
            }
        }
    }

    fn until_drive_done(rx: &std::sync::mpsc::Receiver<ScanEvent>, drive: usize) -> Vec<ScanEvent> {
        let start = Instant::now();
        let mut v = Vec::new();
        loop {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "no DriveScanDone({drive}) after {:?}",
                summary(&v)
            );
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(ScanEvent::DriveScanDone { drive: d }) if d == drive => return v,
                Ok(e) => v.push(e),
                Err(_) => {}
            }
        }
    }

    fn thumbs(events: &[ScanEvent]) -> Vec<u64> {
        events
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Finding(f) if f.rule == Some("thumbnails") => Some(f.bytes),
                _ => None,
            })
            .collect()
    }

    /// *Scan again*: the scanner says it restarted before anything else,
    /// lists the drives afresh and measures what is on disk now; a drive
    /// command for a drive it doesn't have still ends with Done.
    #[test]
    fn scan_again_starts_over_with_what_is_on_disk_now() {
        let base = std::env::temp_dir().join(format!("mopper-rescan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        let explorer = local.join("Microsoft").join("Windows").join("Explorer");
        fs::create_dir_all(&explorer).unwrap();
        fs::write(
            explorer.join("thumbcache_32.db"),
            vec![0u8; 2 * MB as usize],
        )
        .unwrap();
        let drive = Drive {
            root: base.clone(),
            label: String::new(),
            kind: DriveKind::Internal,
            total: 0,
            free: 0,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };
        let (scan, h) = serving(
            vec![drive],
            KnownDirs {
                local_appdata: Some(local.clone()),
                ..Default::default()
            },
        );
        let first = until_done(&scan.events);
        fs::write(explorer.join("thumbcache_48.db"), vec![0u8; MB as usize]).unwrap();
        scan.commands.send(Command::Rescan).unwrap();
        let second = until_done(&scan.events);
        scan.commands.send(Command::ScanDrive(7)).unwrap();
        let missing = until_drive_done(&scan.events, 7);
        // The drive's path is the test folder's: not printed (public CI logs).
        // `summary` writes phases unescaped, so Windows' backslashes match.
        let path = base.display().to_string();
        let shown = |v: &[ScanEvent]| -> Vec<String> {
            summary(v)
                .into_iter()
                .map(|e| e.replace(&path, "<test drive>"))
                .collect()
        };
        let (a, b) = (shown(&first), shown(&second));
        assert!(
            a.iter().chain(&b).all(|e| !e.contains(&path)),
            "the test folder's path would be printed"
        );
        assert!(a.iter().any(|e| e.contains("<test drive>")), "{a:?}");
        eprintln!("RESCAN: first scan {a:?}");
        eprintln!("RESCAN: after Scan again {b:?}; thumbnail bytes {:?} then {:?}; unknown drive sent {:?}", thumbs(&first), thumbs(&second), summary(&missing));
        drop(scan);
        h.join().unwrap();
        fs::remove_dir_all(&base).unwrap();
        assert_eq!(thumbs(&first), vec![2 * MB]);
        assert_eq!(
            b[..3],
            [
                "Restarted".to_string(),
                "KnownDirs".into(),
                "Drives(1)".into()
            ]
        );
        assert_eq!(thumbs(&second), vec![3 * MB]);
        assert!(b.iter().any(|e| e == "DriveDone { drive: 0 }"), "{b:?}");
        assert!(missing.is_empty(), "{:?}", summary(&missing));
    }

    fn summary(events: &[ScanEvent]) -> Vec<String> {
        events
            .iter()
            .map(|e| match e {
                ScanEvent::Finding(f) => format!("Finding({:?})", f.title),
                ScanEvent::RecycleBin { drive, bytes } => {
                    format!("RecycleBin {{ drive: {drive}, bytes: {bytes} }}")
                }
                ScanEvent::DriveInfo {
                    drive,
                    label,
                    total,
                    free,
                } => {
                    format!(
                        "DriveInfo {{ drive: {drive}, label: {label:?}, total: {total}, free: {free} }}"
                    )
                }
                ScanEvent::DriveSpace {
                    drive,
                    free,
                    recycle_bin,
                } => {
                    format!(
                        "DriveSpace {{ drive: {drive}, free: {free}, recycle_bin: {recycle_bin:?} }}"
                    )
                }
                ScanEvent::DriveDone { drive, .. } => format!("DriveDone {{ drive: {drive} }}"),
                ScanEvent::DriveFailed { drive, reason } => {
                    format!("DriveFailed {{ drive: {drive}, reason: {reason:?} }}")
                }
                ScanEvent::DriveChild { drive, node } => {
                    format!("DriveChild {{ drive: {drive}, {:?} }}", node.name)
                }
                ScanEvent::DriveRootFiles { drive, .. } => {
                    format!("DriveRootFiles {{ drive: {drive} }}")
                }
                ScanEvent::Phase(p) => format!("Phase(\"{p}\")"),
                ScanEvent::InstalledApps(a) => format!("InstalledApps({})", a.len()),
                ScanEvent::KnownDirs(_) => "KnownDirs".into(),
                ScanEvent::Drives(d) => format!("Drives({})", d.len()),
                ScanEvent::Unlisted(u) => {
                    format!("Unlisted({:?})", u.iter().map(|x| x.0).collect::<Vec<_>>())
                }
                ScanEvent::Done => "Done".into(),
                ScanEvent::Stopped => "Stopped".into(),
                ScanEvent::DriveScanDone { drive } => format!("DriveScanDone {{ drive: {drive} }}"),
                ScanEvent::DriveScanStopped { drive } => {
                    format!("DriveScanStopped {{ drive: {drive} }}")
                }
                ScanEvent::Restarted => "Restarted".into(),
            })
            .collect()
    }

    /// A USB drive holding AppData (a redirected profile): nothing on it is
    /// listed until the user clicks Scan for it (decision 7). The trace is
    /// every folder `list_dir` opened, taken from `walk::LISTED`.
    #[test]
    fn nothing_on_another_drive_is_read_before_consent() {
        let base = std::env::temp_dir().join(format!("mopper-consent-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (int, ext) = (base.join("int"), base.join("ext"));
        let local = ext.join("AppData").join("Local");
        let explorer = local.join("Microsoft").join("Windows").join("Explorer");
        fs::create_dir_all(&explorer).unwrap();
        fs::write(
            explorer.join("thumbcache_32.db"),
            vec![0u8; 2 * 1024 * 1024],
        )
        .unwrap();
        fs::create_dir_all(local.join("ZzqConsentApp").join("Data")).unwrap();
        fs::write(
            local.join("ZzqConsentApp").join("Data").join("f.bin"),
            vec![0u8; 2 * 1024 * 1024],
        )
        .unwrap();
        fs::create_dir_all(int.join("Windows")).unwrap();
        fs::write(int.join("Windows").join("w.bin"), b"internal").unwrap();
        let drive = |root: &PathBuf, kind| Drive {
            root: root.clone(),
            label: String::new(),
            kind,
            total: 0,
            free: 0,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };
        let drives = vec![
            drive(&int, DriveKind::Internal),
            drive(&ext, DriveKind::Removable),
        ];
        let (mut cx, rx) = ctx(KnownDirs {
            local_appdata: Some(local.clone()),
            windir: Some(int.join("Windows")),
            ..Default::default()
        });
        let listed = |root: &Path| -> Vec<String> {
            crate::walk::LISTED
                .lock()
                .unwrap()
                .iter()
                .filter(|p| is_within(p, root))
                .map(|p| p.strip_prefix(&base).unwrap_or(p).display().to_string())
                .collect()
        };

        // What run() does before any ScanDrive command.
        let all = before_consent(&mut cx, &drives);
        targeted(&cx);
        walk_drive(&cx, 0, &drives[0]);
        let before: Vec<ScanEvent> = rx.try_iter().collect();
        let (ext_before, int_before) = (listed(&ext), listed(&int));
        // Every line goes through rel_text: no runner folder names in CI logs.
        let say = |s: String| eprintln!("{}", crate::clean::tests::rel_text(&s));
        say("CONSENT fixture: internal drive %TEMP%\\mopper-consent-N\\int, USB drive ...\\ext holding AppData\\Local".into());
        say(format!(
            "CONSENT before ScanDrive: known folders kept = {:?}",
            cx.dirs
        ));
        say(format!(
            "CONSENT before ScanDrive: events {:?}",
            summary(&before)
        ));
        say(format!(
            "CONSENT before ScanDrive: folders listed on the internal drive: {int_before:?}"
        ));
        say(format!(
            "CONSENT before ScanDrive: folders listed on the USB drive: {ext_before:?}"
        ));

        // The user clicks Scan for the USB drive.
        opted_in(&mut cx, &all, 1, &drives[1]);
        let after: Vec<ScanEvent> = rx.try_iter().collect();
        let ext_after = listed(&ext);
        say(format!(
            "CONSENT after ScanDrive(1): events {:?}",
            summary(&after)
        ));
        say(format!(
            "CONSENT after ScanDrive(1): folders listed on the USB drive: {ext_after:?}"
        ));
        fs::remove_dir_all(&base).unwrap();

        assert!(
            ext_before.is_empty(),
            "nothing on the USB drive is listed before consent"
        );
        assert!(!int_before.is_empty(), "the internal drive is scanned");
        assert!(!before
            .iter()
            .any(|e| matches!(e, ScanEvent::Finding(_) | ScanEvent::RecycleBin { .. })));
        let titles: Vec<String> = after
            .iter()
            .filter_map(|e| {
                if let ScanEvent::Finding(f) = e {
                    Some(f.title.clone())
                } else {
                    None
                }
            })
            .collect();
        assert!(titles.iter().any(|t| t.contains("Thumbnail")), "{titles:?}");
        assert!(
            titles.iter().any(|t| t.contains("ZzqConsentApp")),
            "{titles:?}"
        );
        assert!(after
            .iter()
            .any(|e| matches!(e, ScanEvent::RecycleBin { drive: 1, .. })));
        assert!(!ext_after.is_empty());
    }

    /// All nine developer caches over 1 MB emit one `Group::CachesTemp`
    /// finding each, zero `Group::Leftovers` findings, exclude sensitive
    /// sibling files, and stay read-only while `DECISION_28` is false.
    #[test]
    fn scans_all_nine_developer_caches_without_leftover_false_positives() {
        let base = std::env::temp_dir().join(format!("mopper-dev-caches-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        let roaming = base.join("Roaming");
        let profile = base.join("Profile");

        let write_file = |p: PathBuf, len: usize| {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, vec![0u8; len]).unwrap();
        };

        let one_mb = MB as usize;
        let half_mb = (MB / 2) as usize;
        let extra = 100 * 1024;

        write_file(local.join("npm-cache").join("a.tgz"), one_mb);
        write_file(roaming.join("npm-cache").join("b.tgz"), one_mb);
        write_file(
            local.join("pip").join("Cache").join("pkg.whl"),
            one_mb + extra,
        );
        write_file(
            profile
                .join(".cargo")
                .join("registry")
                .join("cache")
                .join("c.crate"),
            half_mb,
        );
        write_file(
            profile
                .join(".cargo")
                .join("registry")
                .join("src")
                .join("lib.rs"),
            half_mb,
        );
        write_file(
            profile
                .join(".cargo")
                .join("git")
                .join("checkouts")
                .join("g.rs"),
            half_mb,
        );
        // Sibling non-cache files that must never be counted.
        write_file(
            profile.join(".cargo").join("bin").join("tool.exe"),
            2 * one_mb,
        );
        write_file(profile.join(".cargo").join("credentials.toml"), 1024);
        write_file(
            profile.join(".nuget").join("packages").join("pkg.nupkg"),
            one_mb,
        );
        write_file(
            local.join("NuGet").join("v3-cache").join("idx.dat"),
            half_mb,
        );
        write_file(
            profile.join(".gradle").join("caches").join("build.bin"),
            one_mb + extra,
        );
        write_file(profile.join(".gradle").join("gradle.properties"), 1024);
        write_file(
            local.join("Yarn").join("Cache").join("pkg.tgz"),
            one_mb + extra,
        );
        write_file(local.join("pnpm-cache").join("meta.json"), one_mb + extra);
        write_file(
            local.join("uv").join("cache").join("wheel.whl"),
            one_mb + extra,
        );
        write_file(
            local.join("ms-playwright").join("browser.bin"),
            one_mb + extra,
        );

        let dirs = KnownDirs {
            local_appdata: Some(local),
            appdata: Some(roaming),
            userprofile: Some(profile),
            ..Default::default()
        };
        let (cx, rx) = ctx(dirs);
        let claimed = caches(&cx);
        app_leftovers(&cx, &claimed);
        let findings: Vec<Finding> = rx
            .try_iter()
            .filter_map(|e| match e {
                ScanEvent::Finding(f) => Some(*f),
                _ => None,
            })
            .collect();
        fs::remove_dir_all(&base).unwrap();

        let leftovers: Vec<&str> = findings
            .iter()
            .filter(|f| f.group == Group::Leftovers)
            .map(|f| f.title.as_str())
            .collect();
        assert!(
            leftovers.is_empty(),
            "developer caches must not appear as leftovers: {leftovers:?}"
        );

        let mut rule_ids: Vec<&str> = findings
            .iter()
            .filter(|f| f.group == Group::CachesTemp)
            .filter_map(|f| f.rule)
            .collect();
        rule_ids.sort();
        let mut expected = vec![
            "npm-cache",
            "pip-cache",
            "cargo-cache",
            "nuget-cache",
            "gradle-cache",
            "yarn-cache",
            "pnpm-cache",
            "uv-cache",
            "playwright-browsers",
        ];
        expected.sort();
        assert_eq!(rule_ids, expected);

        let by_rule = |id: &str| findings.iter().find(|f| f.rule == Some(id)).unwrap();
        assert_eq!(
            by_rule("cargo-cache").bytes,
            3 * half_mb as u64,
            "must not count .cargo\\bin or credentials"
        );
        assert_eq!(
            by_rule("gradle-cache").bytes,
            (one_mb + extra) as u64,
            "must not count gradle.properties"
        );
        assert_eq!(by_rule("npm-cache").bytes, 2 * one_mb as u64);
        assert_eq!(by_rule("nuget-cache").bytes, (one_mb + half_mb) as u64);

        // With DECISION_28 = false, every developer cache stays read-only.
        for f in &findings {
            assert!(
                !f.cleanable(),
                "{:?} must not be cleanable while DECISION_28 is false",
                f.rule
            );
            assert!(
                !f.selectable(),
                "{:?} must have no checkbox while DECISION_28 is false",
                f.rule
            );
            assert!(
                f.hold().is_some(),
                "{:?} must show a hold message while DECISION_28 is false",
                f.rule
            );
            assert!(!f.preselect, "{:?} must never be preselected", f.rule);
            assert_eq!(f.action, Action::DeleteNow);
        }

        // With DECISION_28 = true in tests, every developer cache becomes
        // cleanable and opt-in (unchecked by default).
        rules::with_dev_cache_cleanup(true, || {
            for f in &findings {
                assert!(
                    f.cleanable(),
                    "{:?} must be cleanable when DECISION_28 is true",
                    f.rule
                );
                assert!(
                    f.selectable(),
                    "{:?} must be selectable when DECISION_28 is true",
                    f.rule
                );
                assert!(
                    f.hold().is_none(),
                    "{:?} must clear hold when DECISION_28 is true",
                    f.rule
                );
                assert!(
                    !f.default_selected(),
                    "{:?} must remain opt-in (unchecked by default)",
                    f.rule
                );
            }
        });
    }

    /// A fast `only_files` rule (`thumbnails`) emits before slow recursive
    /// walks (`user-temp` and `inetcache`, both earlier in `RULES`) finish.
    #[test]
    fn fast_cache_rule_emits_before_slow_recursive_walk() {
        let base =
            std::env::temp_dir().join(format!("mopper-parallel-caches-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let temp = base.join("Temp");
        let local = base.join("Local");
        let inet = local.join("Microsoft").join("Windows").join("INetCache");
        let explorer = local.join("Microsoft").join("Windows").join("Explorer");

        for i in 0..40 {
            for j in 0..10 {
                let d = temp.join(format!("t{i:02}")).join(format!("s{j:02}"));
                fs::create_dir_all(&d).unwrap();
                fs::write(d.join("a.tmp"), b"temp").unwrap();
            }
        }
        for i in 0..30 {
            for j in 0..10 {
                let d = inet.join(format!("c{i:02}")).join(format!("s{j:02}"));
                fs::create_dir_all(&d).unwrap();
                fs::write(d.join("f.dat"), vec![0u8; 4 * 1024]).unwrap();
            }
        }
        fs::create_dir_all(&explorer).unwrap();
        fs::write(
            explorer.join("thumbcache_32.db"),
            vec![0u8; 2 * MB as usize],
        )
        .unwrap();

        let (cx, rx) = ctx(KnownDirs {
            temp: Some(temp.clone()),
            local_appdata: Some(local.clone()),
            ..Default::default()
        });
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let claimed = pool.install(|| caches(&cx));

        let findings: Vec<(Option<&'static str>, u64)> = rx
            .try_iter()
            .filter_map(|e| match e {
                ScanEvent::Finding(f) => Some((f.rule, f.bytes)),
                _ => None,
            })
            .collect();
        eprintln!(
            "PARALLEL CACHES: emitted order {findings:?}; claimed paths: {}",
            claimed.len()
        );
        fs::remove_dir_all(&base).unwrap();

        assert_eq!(
            findings.first().map(|f| f.0),
            Some(Some("thumbnails")),
            "thumbnails must emit before slow recursive rules: {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|&(r, b)| r == Some("thumbnails") && b == 2 * MB),
            "{findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|&(r, b)| r == Some("inetcache") && b == 300 * 4 * 1024),
            "{findings:?}"
        );
        assert!(
            claimed.iter().any(|(p, _, _)| p == &temp),
            "user-temp path must be recorded in Claimed"
        );
        assert!(
            claimed
                .iter()
                .any(|(p, b, listed)| p == &explorer && *b == 2 * MB && *listed),
            "thumbnails path must be recorded in Claimed"
        );
        assert!(
            claimed
                .iter()
                .any(|(p, b, listed)| p == &inet && *b == 300 * 4 * 1024 && *listed),
            "inetcache path must be recorded in Claimed"
        );
    }

    /// Upfront reservation keeps strict `RULES` priority: when a later rule or
    /// Chromium cache overlaps an earlier rule's directory, the earlier rule
    /// owns it and nothing is double-counted.
    #[test]
    fn pre_claimed_deduplication_preserves_rule_priority() {
        let base = std::env::temp_dir().join(format!("mopper-preclaim-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        // Point %TEMP% at %LOCALAPPDATA% so `user-temp` (rule 0) covers
        // everything under Local, including `thumbnails` and a Chromium app.
        let explorer = local.join("Microsoft").join("Windows").join("Explorer");
        fs::create_dir_all(&explorer).unwrap();
        fs::write(
            explorer.join("thumbcache_32.db"),
            vec![0u8; 2 * MB as usize],
        )
        .unwrap();
        let app = local.join("ZzqOverlapApp");
        for dir in ["GPUCache", "Cache"] {
            fs::create_dir_all(app.join(dir)).unwrap();
            fs::write(app.join(dir).join("f.bin"), vec![0u8; 2 * MB as usize]).unwrap();
        }

        let (cx, rx) = ctx(KnownDirs {
            temp: Some(local.clone()),
            local_appdata: Some(local.clone()),
            ..Default::default()
        });
        let claimed = caches(&cx);
        let rules_emitted: Vec<Option<&'static str>> = rx
            .try_iter()
            .filter_map(|e| match e {
                ScanEvent::Finding(f) => Some(f.rule),
                _ => None,
            })
            .collect();
        eprintln!(
            "PRECLAIM: claimed count {}, rules emitted {rules_emitted:?}",
            claimed.len()
        );
        fs::remove_dir_all(&base).unwrap();

        assert_eq!(
            claimed.len(),
            1,
            "only the first covering rule should claim overlapping paths"
        );
        assert_eq!(claimed[0].0, local);
        assert!(
            !rules_emitted.contains(&Some("thumbnails")),
            "thumbnails is inside TEMP so user-temp owns it"
        );
        assert!(
            !rules_emitted.contains(&Some("chromium-layout")),
            "chromium cache is inside TEMP so user-temp owns it"
        );
    }

    /// Cheap named-file rules (`thumbnails`) emit before Chromium discovery
    /// begins; cancelling when `thumbnails` arrives prevents Chromium discovery
    /// from ever listing app folders.
    #[test]
    fn fast_rules_emit_before_chromium_discovery() {
        let base = std::env::temp_dir().join(format!("mopper-fast-first-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        let explorer = local.join("Microsoft").join("Windows").join("Explorer");
        fs::create_dir_all(&explorer).unwrap();
        fs::write(
            explorer.join("thumbcache_32.db"),
            vec![0u8; 2 * MB as usize],
        )
        .unwrap();
        let chromium_app = local.join("ZzqChromiumFirstTest");
        for dir in ["GPUCache", "Cache"] {
            fs::create_dir_all(chromium_app.join(dir)).unwrap();
            fs::write(
                chromium_app.join(dir).join("f.bin"),
                vec![0u8; 2 * MB as usize],
            )
            .unwrap();
        }

        // 1. Cancel as soon as the first finding triggers repaint: thumbnails
        //    must have already emitted, and Chromium discovery must never list
        //    the Chromium app folder.
        crate::walk::LISTED.lock().unwrap().clear();
        let (mut cx, rx) = ctx(KnownDirs {
            local_appdata: Some(local.clone()),
            ..Default::default()
        });
        let cancel_on_emit = cx.cancel.clone();
        cx.repaint = Arc::new(move || {
            cancel_on_emit.store(true, Relaxed);
        });
        let claimed = caches(&cx);
        let listed_after_cancel: Vec<PathBuf> = crate::walk::LISTED
            .lock()
            .unwrap()
            .iter()
            .filter(|p| is_within(p, &chromium_app))
            .cloned()
            .collect();
        let cancelled_rules: Vec<Option<&'static str>> = rx
            .try_iter()
            .filter_map(|e| match e {
                ScanEvent::Finding(f) => Some(f.rule),
                _ => None,
            })
            .collect();
        assert_eq!(
            cancelled_rules,
            vec![Some("thumbnails")],
            "thumbnails should emit before Chromium discovery runs"
        );
        assert!(
            listed_after_cancel.is_empty(),
            "Chromium app folder was listed before thumbnails emitted: {listed_after_cancel:?}"
        );
        assert!(
            claimed
                .iter()
                .any(|(p, b, listed)| p == &explorer && *b == 2 * MB && *listed),
            "thumbnails path must be recorded in Claimed"
        );

        // 2. Uncancelled run emits thumbnails first and then Chromium cache,
        //    recording both in Claimed.
        let (cx, rx) = ctx(KnownDirs {
            local_appdata: Some(local.clone()),
            ..Default::default()
        });
        let claimed = caches(&cx);
        let rules_emitted: Vec<Option<&'static str>> = rx
            .try_iter()
            .filter_map(|e| match e {
                ScanEvent::Finding(f) => Some(f.rule),
                _ => None,
            })
            .collect();
        fs::remove_dir_all(&base).unwrap();

        assert_eq!(
            rules_emitted,
            vec![Some("thumbnails"), Some("chromium-layout")],
            "thumbnails must emit before Chromium cache findings: {rules_emitted:?}"
        );
        assert!(
            claimed
                .iter()
                .any(|(p, b, listed)| p == &explorer && *b == 2 * MB && *listed),
            "thumbnails path must be recorded in Claimed"
        );
        assert!(
            claimed
                .iter()
                .any(|(p, b, listed)| p == &chromium_app.join("Cache") && *b == 2 * MB && *listed),
            "Chromium Cache path must be recorded in Claimed"
        );
    }

    /// Cheap named-file rules (`thumbnails`) emit before trailing wildcard
    /// rules (`store-app-caches`, `firefox`) expand; cancelling when
    /// `thumbnails` arrives prevents `Packages` from ever being listed.
    #[test]
    fn fast_rules_emit_before_wildcard_rule_expansion() {
        let base =
            std::env::temp_dir().join(format!("mopper-fast-wildcard-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        let explorer = local.join("Microsoft").join("Windows").join("Explorer");
        fs::create_dir_all(&explorer).unwrap();
        fs::write(
            explorer.join("thumbcache_32.db"),
            vec![0u8; 2 * MB as usize],
        )
        .unwrap();

        let packages = local.join("Packages");
        for i in 0..5 {
            let pkg = packages.join(format!("ZzqStorePkg{i}_abc"));
            fs::create_dir_all(pkg.join("AC").join("INetCache")).unwrap();
            fs::create_dir_all(pkg.join("TempState")).unwrap();
        }
        let pkg0_inet = packages
            .join("ZzqStorePkg0_abc")
            .join("AC")
            .join("INetCache");
        let pkg1_temp = packages.join("ZzqStorePkg1_abc").join("TempState");
        fs::write(pkg0_inet.join("web.dat"), vec![0u8; 2 * MB as usize]).unwrap();
        fs::write(pkg1_temp.join("tmp.dat"), vec![0u8; 2 * MB as usize]).unwrap();

        // 1. Cancel as soon as the first finding triggers repaint: thumbnails
        //    must have already emitted, and Packages must never have been listed.
        crate::walk::LISTED.lock().unwrap().clear();
        let (mut cx, rx) = ctx(KnownDirs {
            local_appdata: Some(local.clone()),
            ..Default::default()
        });
        let cancel_on_emit = cx.cancel.clone();
        cx.repaint = Arc::new(move || {
            cancel_on_emit.store(true, Relaxed);
        });
        let claimed = caches(&cx);
        let listed_packages: Vec<PathBuf> = crate::walk::LISTED
            .lock()
            .unwrap()
            .iter()
            .filter(|p| is_within(p, &packages))
            .cloned()
            .collect();
        let cancelled_rules: Vec<Option<&'static str>> = rx
            .try_iter()
            .filter_map(|e| match e {
                ScanEvent::Finding(f) => Some(f.rule),
                _ => None,
            })
            .collect();
        assert_eq!(
            cancelled_rules,
            vec![Some("thumbnails")],
            "thumbnails should emit before wildcard rule expansion runs"
        );
        assert!(
            listed_packages.is_empty(),
            "Packages was listed before thumbnails emitted (count: {})",
            listed_packages.len()
        );
        assert!(
            claimed
                .iter()
                .any(|(p, b, listed)| p == &explorer && *b == 2 * MB && *listed),
            "thumbnails path must be recorded in Claimed"
        );

        // 2. Uncancelled run emits thumbnails first and then store-app-caches,
        //    recording all measured paths in Claimed.
        let (cx, rx) = ctx(KnownDirs {
            local_appdata: Some(local.clone()),
            ..Default::default()
        });
        let claimed = caches(&cx);
        let rules_emitted: Vec<Option<&'static str>> = rx
            .try_iter()
            .filter_map(|e| match e {
                ScanEvent::Finding(f) => Some(f.rule),
                _ => None,
            })
            .collect();
        fs::remove_dir_all(&base).unwrap();

        assert_eq!(
            rules_emitted,
            vec![Some("thumbnails"), Some("store-app-caches")],
            "thumbnails must emit before store-app-caches: {rules_emitted:?}"
        );
        assert!(
            claimed
                .iter()
                .any(|(p, b, listed)| p == &explorer && *b == 2 * MB && *listed),
            "thumbnails path must be recorded in Claimed"
        );
        assert!(
            claimed
                .iter()
                .any(|(p, b, listed)| p == &pkg0_inet && *b == 2 * MB && *listed),
            "Store INetCache path must be recorded in Claimed"
        );
        assert!(
            claimed
                .iter()
                .any(|(p, b, listed)| p == &pkg1_temp && *b == 2 * MB && *listed),
            "Store TempState path must be recorded in Claimed"
        );
    }

    #[test]
    fn reserve_task_deduplicates_overlaps_and_preserves_siblings() {
        let make_kind = |rule: &'static str| Kind {
            title: rule.into(),
            app: rule.into(),
            consequence: String::new(),
            evidence: vec![],
            rule: Some(rule),
            confidence: Confidence::Verified,
            action: Action::Recycle,
            m: WHOLE_FOLDER,
        };

        let mut reserved: Vec<String> = Vec::new();
        let mut tasks: Vec<CacheTask> = Vec::new();

        // Initial reservation.
        reserve_task(
            &mut reserved,
            &mut tasks,
            vec![PathBuf::from(r"C:\Users\Me\Cache")],
            make_kind("first"),
        );
        assert_eq!(tasks.len(), 1);
        assert_eq!(reserved, vec![r"c:\users\me\cache"]);

        // Exact duplicate is rejected.
        reserve_task(
            &mut reserved,
            &mut tasks,
            vec![PathBuf::from(r"C:\Users\Me\Cache")],
            make_kind("exact-dup"),
        );
        assert_eq!(tasks.len(), 1);

        // Case difference and mixed slashes/trailing slash are rejected.
        reserve_task(
            &mut reserved,
            &mut tasks,
            vec![PathBuf::from("c:/USERS/me/CACHE/")],
            make_kind("case-dup"),
        );
        assert_eq!(tasks.len(), 1);

        // Nested child inside reserved path is rejected.
        reserve_task(
            &mut reserved,
            &mut tasks,
            vec![PathBuf::from(r"C:\Users\Me\Cache\Sub\Leaf")],
            make_kind("child"),
        );
        assert_eq!(tasks.len(), 1);

        // Enclosing parent of reserved path is rejected.
        reserve_task(
            &mut reserved,
            &mut tasks,
            vec![PathBuf::from(r"C:\Users\Me")],
            make_kind("parent"),
        );
        assert_eq!(tasks.len(), 1);

        // Disjoint sibling prefixes sharing the same prefix string are kept.
        reserve_task(
            &mut reserved,
            &mut tasks,
            vec![
                PathBuf::from(r"C:\Users\Me\Cache2"),
                PathBuf::from(r"C:\Users\Me\Cache-old"),
            ],
            make_kind("siblings"),
        );
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[1].paths.len(), 2);
        assert_eq!(
            reserved,
            vec![
                r"c:\users\me\cache",
                r"c:\users\me\cache2",
                r"c:\users\me\cache-old",
            ]
        );

        // Mixed batch keeps only non-overlapping paths and appends only those.
        reserve_task(
            &mut reserved,
            &mut tasks,
            vec![
                PathBuf::from(r"C:\Users\Me\Cache\Deep"),
                PathBuf::from("c:/users/me/Other"),
            ],
            make_kind("mixed"),
        );
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[2].paths, vec![PathBuf::from("c:/users/me/Other")]);
        assert_eq!(reserved.len(), 4);
        assert_eq!(reserved[3], r"c:\users\me\other");
    }

    #[test]
    fn leftover_finding_handles_deep_folders_empty_dirs_depth4_personal_and_deep_unmeasured_cache()
    {
        let base =
            std::env::temp_dir().join(format!("mopper-leftover-depth-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        let app = local.join("ZzqDepthApp");

        // Top-level empty folder (should be folded away, not listed in `inside`).
        fs::create_dir_all(app.join("EmptyDir")).unwrap();
        // Top-level file.
        fs::write(app.join("top.bin"), vec![0u8; 100]).unwrap();
        // Deep regular folder past depth 4 (depth 6): must still be counted in totals.
        let deep_regular = app.join("d1/d2/d3/d4/d5/d6");
        fs::create_dir_all(&deep_regular).unwrap();
        fs::write(deep_regular.join("deep.bin"), vec![0u8; 1_500]).unwrap();
        // Small personal folder at depth 4 (a/b/c/Saves): must be detected in `personal`.
        let depth4_saves = app.join("a/b/c/Saves");
        fs::create_dir_all(&depth4_saves).unwrap();
        fs::write(depth4_saves.join("slot1.sav"), vec![0u8; 500]).unwrap();
        // Deep unmeasured listed_caches path at depth 6: must be subtracted from `bytes`.
        let deep_cache = app.join("c1/c2/c3/c4/c5/Cache");
        fs::create_dir_all(&deep_cache).unwrap();
        fs::write(deep_cache.join("entry.dat"), vec![0u8; 4_000]).unwrap();

        let dirs = KnownDirs {
            local_appdata: Some(local),
            ..Default::default()
        };
        let cand = leftovers::Candidate {
            name: "ZzqDepthApp".into(),
            path: app.clone(),
            place: "AppData\\Local",
        };
        let cancel = AtomicBool::new(false);
        let f = leftover_finding(&cand, &[], &[(deep_cache.clone(), None)], &dirs, &cancel, 0)
            .expect("leftover finding");
        fs::remove_dir_all(&base).unwrap();

        // Total on disk is 100 + 1,500 + 500 + 4,000 = 6,100 B; minus 4,000 B deep cache = 2,100 B.
        assert_eq!(f.bytes, 2_100);
        assert_eq!(f.files, 3);
        assert_eq!(f.exclude, vec![deep_cache]);
        assert_eq!(
            f.personal.len(),
            1,
            "depth-4 Saves folder must be detected: {:?}",
            f.personal
        );
        assert_eq!(f.personal[0].path, depth4_saves);
        assert_eq!(f.personal[0].bytes, 500);
        assert!(
            !f.inside.iter().any(|(name, _)| name == "EmptyDir"),
            "empty folders should be folded: {:?}",
            f.inside
        );
        assert!(
            f.inside
                .iter()
                .any(|(name, bytes)| name == "Files" && *bytes == 100),
            "{:?}",
            f.inside
        );
    }

    #[test]
    fn leftover_finding_skips_measured_caches_and_preserves_accounting() {
        let base =
            std::env::temp_dir().join(format!("mopper-leftover-skip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        let app = local.join("ZzqSkipCacheApp");

        // Regular app data.
        fs::create_dir_all(app.join("Data")).unwrap();
        fs::write(app.join("app.bin"), vec![0u8; 200]).unwrap();
        fs::write(app.join("Data/state.bin"), vec![0u8; 300]).unwrap();

        // Pre-measured (Some) top-level caches: must never be listed.
        let cache = app.join("Cache");
        let cache_data = cache.join("Cache_Data");
        fs::create_dir_all(&cache_data).unwrap();
        fs::write(cache_data.join("chunk.bin"), vec![0u8; 5_000]).unwrap();

        let gpu_cache = app.join("GPUCache");
        fs::create_dir_all(&gpu_cache).unwrap();
        fs::write(gpu_cache.join("shader.bin"), vec![0u8; 2_000]).unwrap();

        // Pre-measured (Some) cache inside a personal folder: must be skipped so
        // PersonalData.bytes is not inflated and reclaimable() does not double-subtract.
        let user_data = app.join("User Data");
        let code_cache = user_data.join("Default/Code Cache");
        fs::create_dir_all(&code_cache).unwrap();
        fs::write(user_data.join("profile.db"), vec![0u8; 1_000]).unwrap();
        fs::write(code_cache.join("js.bin"), vec![0u8; 4_000]).unwrap();

        // Unmeasured (None) cache (as passed by uninstall::left_behind): must still
        // be walked and subtracted from bytes.
        let fresh_cache = app.join("FreshCache");
        fs::create_dir_all(&fresh_cache).unwrap();
        fs::write(fresh_cache.join("live.bin"), vec![0u8; 1_500]).unwrap();

        let dirs = KnownDirs {
            local_appdata: Some(local),
            ..Default::default()
        };
        let cand = leftovers::Candidate {
            name: "ZzqSkipCacheApp".into(),
            path: app.clone(),
            place: "AppData\\Local",
        };
        let listed_caches = vec![
            (cache.clone(), Some(5_000)),
            (gpu_cache.clone(), Some(2_000)),
            (code_cache.clone(), Some(4_000)),
            (fresh_cache.clone(), None),
        ];

        let cancel = AtomicBool::new(false);
        let listed_start = crate::walk::LISTED.lock().unwrap().len();
        let f = leftover_finding(&cand, &[], &listed_caches, &dirs, &cancel, 0)
            .expect("leftover finding");
        let listed_under_app: Vec<PathBuf> = crate::walk::LISTED.lock().unwrap()[listed_start..]
            .iter()
            .filter(|p| is_within(p, &app))
            .cloned()
            .collect();

        // No Some(b) cache directory (or descendant) was listed.
        for skipped in [&cache, &cache_data, &gpu_cache, &code_cache] {
            assert!(
                !listed_under_app.iter().any(|p| is_within(p, skipped)),
                "pre-measured cache {} must not be listed; listed: {:?}",
                skipped.display(),
                listed_under_app
            );
        }
        // Unmeasured None cache was still listed so its current size could be subtracted.
        assert!(
            listed_under_app.iter().any(|p| is_within(p, &fresh_cache)),
            "unmeasured cache {} must still be listed; listed: {:?}",
            fresh_cache.display(),
            listed_under_app
        );

        // Non-cache bytes: 200 (app.bin) + 300 (Data/state.bin) + 1_000 (User Data/profile.db) = 1_500.
        assert_eq!(f.bytes, 1_500);
        // Walked non-cache files: app.bin, Data/state.bin, User Data/profile.db = 3.
        assert_eq!(f.files, 3);
        assert_eq!(
            f.exclude,
            vec![
                cache.clone(),
                gpu_cache.clone(),
                code_cache.clone(),
                fresh_cache.clone(),
            ]
        );
        assert!(
            !f.inside
                .iter()
                .any(|(name, _)| name == "Cache" || name == "GPUCache"),
            "skipped caches should not appear in inside: {:?}",
            f.inside
        );
        assert!(
            f.inside
                .iter()
                .any(|(name, bytes)| name == "User Data" && *bytes == 1_000),
            "User Data inside size should exclude skipped Code Cache: {:?}",
            f.inside
        );
        assert!(
            f.inside
                .iter()
                .any(|(name, bytes)| name == "Data" && *bytes == 300),
            "{:?}",
            f.inside
        );
        assert!(
            f.inside
                .iter()
                .any(|(name, bytes)| name == "Files" && *bytes == 200),
            "{:?}",
            f.inside
        );

        assert_eq!(f.personal.len(), 1, "personal: {:?}", f.personal);
        assert_eq!(f.personal[0].path, user_data);
        assert_eq!(f.personal[0].bytes, 1_000);
        assert_eq!(f.reclaimable(), 500);

        let expected_cache_note = amount(5_000 + 2_000 + 4_000 + 1_500);
        assert!(
            f.evidence
                .iter()
                .any(|e| e.contains(&expected_cache_note) && e.contains("Caches & temporary files")),
            "evidence should report total caches ({}): {:?}",
            expected_cache_note,
            f.evidence
        );

        // Root candidate equal to a pre-measured cache: must not list c.path and returns None.
        let listed_root_start = crate::walk::LISTED.lock().unwrap().len();
        let root_none =
            leftover_finding(&cand, &[], &[(app.clone(), Some(9_000))], &dirs, &cancel, 0);
        let listed_root: Vec<PathBuf> = crate::walk::LISTED.lock().unwrap()[listed_root_start..]
            .iter()
            .filter(|p| is_within(p, &app))
            .cloned()
            .collect();

        fs::remove_dir_all(&base).unwrap();

        assert!(root_none.is_none());
        assert!(
            listed_root.is_empty(),
            "root matching a Some(b) cache must not be listed: {:?}",
            listed_root
        );
    }

    #[test]
    fn stopping_a_scan_emits_stopped_and_keeps_the_scanner_ready_for_rescan() {
        let base = std::env::temp_dir().join(format!("mopper-stop-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        let ex = local.join("Microsoft").join("Windows").join("Explorer");
        fs::create_dir_all(&ex).unwrap();
        fs::write(ex.join("thumbcache_32.db"), vec![0u8; 4096]).unwrap();
        let dirs = KnownDirs {
            local_appdata: Some(local),
            ..Default::default()
        };
        let drive = Drive {
            root: base.clone(),
            label: "StopTest".into(),
            kind: DriveKind::Internal,
            total: 1 << 30,
            free: 1 << 29,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };

        // 1. Cancelled mid-pass: emits Stopped, never DriveDone or Done.
        let (mut cx, rx) = ctx(dirs.clone());
        cx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let tune = Tuning::from_env();
        first_pass(&mut cx, &pool, &tune, vec![drive.clone()], dirs.clone());
        let evs: Vec<ScanEvent> = rx.try_iter().collect();
        assert!(
            evs.iter().any(|e| matches!(e, ScanEvent::Stopped)),
            "expected Stopped: {:?}",
            summary(&evs)
        );
        assert!(
            !evs.iter()
                .any(|e| matches!(e, ScanEvent::DriveDone { .. } | ScanEvent::Done)),
            "must not emit DriveDone/Done when stopped: {:?}",
            summary(&evs)
        );

        // 2. Full scanner thread: stop() keeps the thread alive so Rescan completes cleanly.
        let (scan, h) = serving(vec![drive], dirs);
        // Drain initial pass to Done (or Stopped).
        let mut saw_end = false;
        let start = Instant::now();
        while !saw_end {
            assert!(start.elapsed() < std::time::Duration::from_secs(10));
            if let Ok(e) = scan
                .events
                .recv_timeout(std::time::Duration::from_millis(20))
            {
                if matches!(e, ScanEvent::Done | ScanEvent::Stopped) {
                    saw_end = true;
                }
            }
        }
        scan.stop();
        scan.commands.send(Command::Rescan).unwrap();
        let mut restarted = false;
        let mut done = false;
        let start = Instant::now();
        while !done {
            assert!(start.elapsed() < std::time::Duration::from_secs(10));
            if let Ok(e) = scan
                .events
                .recv_timeout(std::time::Duration::from_millis(20))
            {
                match e {
                    ScanEvent::Restarted => restarted = true,
                    ScanEvent::Done if restarted => done = true,
                    _ => {}
                }
            }
        }
        assert!(restarted && done);
        drop(scan);
        h.join().unwrap();
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn walk_drive_emits_drive_failed_on_missing_root() {
        let missing =
            std::env::temp_dir().join(format!("mopper-missing-root-{}", std::process::id()));
        let _ = fs::remove_dir_all(&missing);
        let d = Drive {
            root: missing,
            label: "USB".into(),
            kind: DriveKind::Removable,
            total: 256 * 1024 * 1024 * 1024,
            free: 184 * 1024 * 1024 * 1024,
            recycle_bin: 0,
            bus: None,
            hotplug: Some(true),
        };
        let (cx, rx) = ctx(KnownDirs::default());
        walk_drive(&cx, 2, &d);
        let events: Vec<ScanEvent> = rx.try_iter().collect();

        assert_eq!(
            cx.progress.drive.load(Relaxed),
            usize::MAX,
            "progress drive should reset on failure"
        );
        assert!(
            !events.iter().any(|e| matches!(
                e,
                ScanEvent::DriveDone { .. } | ScanEvent::DriveRootFiles { .. }
            )),
            "must not emit DriveDone or DriveRootFiles on root failure: {:?}",
            summary(&events)
        );
        let failed: Vec<(usize, String)> = events
            .iter()
            .filter_map(|e| match e {
                ScanEvent::DriveFailed { drive, reason } => Some((*drive, reason.message())),
                _ => None,
            })
            .collect();
        assert_eq!(
            failed.len(),
            1,
            "expected exactly one DriveFailed event: {:?}",
            summary(&events)
        );
        assert_eq!(failed[0].0, 2);
        assert!(
            failed[0].1.contains("connected") || failed[0].1.contains("found"),
            "unexpected reason: {}",
            failed[0].1
        );
    }

    #[test]
    fn drive_error_reason_maps_common_io_errors() {
        use std::io::{Error, ErrorKind};
        let not_found = drive_error_reason(&Error::new(ErrorKind::NotFound, "missing"));
        assert!(
            not_found.contains("connected") || not_found.contains("found"),
            "{not_found}"
        );
        let denied = drive_error_reason(&Error::new(ErrorKind::PermissionDenied, "denied"));
        assert!(denied.contains("access denied"), "{denied}");
        let net = drive_error_reason(&Error::new(ErrorKind::NotConnected, "offline"));
        assert!(net.contains("network"), "{net}");
        let raw = "raw os error 1117: I/O device error";
        let unknown = drive_error_reason(&Error::other(raw));
        assert!(
            !unknown.message().contains("1117") && !unknown.message().contains("I/O device error"),
            "unclassified raw io::Error leaked into default drive error: {}",
            unknown.message()
        );
        assert_eq!(unknown.technical(), Some(raw));
    }

    #[test]
    fn first_pass_does_not_block_on_slow_recycle_bin() {
        let base = std::env::temp_dir().join(format!("mopper-async-bin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        let ex = local.join("Microsoft").join("Windows").join("Explorer");
        fs::create_dir_all(&ex).unwrap();
        fs::write(ex.join("thumbcache_32.db"), vec![0u8; 2 * MB as usize]).unwrap();

        let dirs = KnownDirs {
            local_appdata: Some(local),
            ..Default::default()
        };
        let internal = Drive {
            root: base.clone(),
            label: "Local Disk".into(),
            kind: DriveKind::Internal,
            total: 1 << 30,
            free: 1 << 29,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };
        let network = Drive {
            root: base.join("offline-net"),
            label: String::new(),
            kind: DriveKind::Network,
            total: 0,
            free: 0,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };

        let (mut cx, rx) = ctx(dirs.clone());
        let (release_tx, release_rx) = channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let bin_roots = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let bin_roots_worker = bin_roots.clone();
        let expected_bin = 42 * 1024 * 1024;
        let drives = vec![internal, network];

        let worker = std::thread::spawn(move || {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(2)
                .build()
                .unwrap();
            let tune = Tuning {
                threads: 2,
                mode: pace::Mode::Normal,
                drives: vec![],
            };
            first_pass_with(&mut cx, &pool, &tune, drives, dirs, &|root| {
                bin_roots_worker.lock().unwrap().push(root.to_path_buf());
                // Block until the test has already observed Drives and the first Finding.
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5));
                expected_bin
            });
        });

        let mut saw_drives = false;
        let mut saw_finding = false;
        let mut saw_bin_early = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !(saw_drives && saw_finding) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for Drives ({saw_drives}) and Finding ({saw_finding}) before RecycleBin completed"
            );
            if let Ok(e) = rx.recv_timeout(Duration::from_millis(20)) {
                match e {
                    ScanEvent::Drives(_) => saw_drives = true,
                    ScanEvent::Finding(_) => saw_finding = true,
                    ScanEvent::RecycleBin { .. } => saw_bin_early = true,
                    _ => {}
                }
            }
        }
        assert!(
            !saw_bin_early,
            "RecycleBin must not have completed before the gate was released"
        );

        // Now allow the slow Recycle Bin query to complete and ensure RecycleBin arrives before Done.
        let _ = release_tx.send(());
        let mut bin_event = None;
        let mut saw_done = false;
        while !saw_done {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for RecycleBin and Done"
            );
            if let Ok(e) = rx.recv_timeout(Duration::from_millis(20)) {
                match e {
                    ScanEvent::RecycleBin { drive, bytes } => {
                        assert!(!saw_done, "RecycleBin must arrive before Done");
                        bin_event = Some((drive, bytes));
                    }
                    ScanEvent::Done => saw_done = true,
                    _ => {}
                }
            }
        }

        worker.join().unwrap();
        let _ = fs::remove_dir_all(&base);

        assert_eq!(bin_event, Some((0, expected_bin)));
        assert_eq!(
            *bin_roots.lock().unwrap(),
            vec![base],
            "only internal drives should have their Recycle Bin queried"
        );
    }

    #[test]
    fn opted_in_network_drive_emits_drive_info_and_skips_recycle_bin() {
        let base = std::env::temp_dir().join(format!("mopper-optin-net-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("Shared")).unwrap();
        fs::write(
            base.join("Shared").join("doc.bin"),
            vec![0u8; 2 * 1024 * 1024],
        )
        .unwrap();

        let net = Drive {
            root: base.clone(),
            label: String::new(),
            kind: DriveKind::Network,
            total: 0,
            free: 0,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };
        let (mut cx, rx) = ctx(KnownDirs::default());
        opted_in_with(&mut cx, &KnownDirs::default(), 1, &net, &|_| {
            Some(("Media".into(), 2_000_000_000_000, 500_000_000_000))
        });
        let events: Vec<ScanEvent> = rx.try_iter().collect();
        let _ = fs::remove_dir_all(&base);

        assert!(
            events.iter().any(|e| matches!(
                e,
                ScanEvent::DriveInfo {
                    drive: 1,
                    label,
                    total: 2_000_000_000_000,
                    free: 500_000_000_000,
                } if label == "Media"
            )),
            "expected DriveInfo for opted-in network drive: {:?}",
            summary(&events)
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ScanEvent::RecycleBin { .. })),
            "network drives must not emit RecycleBin: {:?}",
            summary(&events)
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ScanEvent::DriveDone { drive: 1, .. })),
            "expected DriveDone for reachable network drive: {:?}",
            summary(&events)
        );

        // Offline/unreachable network drive: volume_info returns None, walk emits DriveFailed.
        let offline = Drive {
            root: base.join("definitely-missing"),
            label: String::new(),
            kind: DriveKind::Network,
            total: 0,
            free: 0,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };
        let (mut cx, rx) = ctx(KnownDirs::default());
        opted_in_with(&mut cx, &KnownDirs::default(), 2, &offline, &|_| None);
        let events: Vec<ScanEvent> = rx.try_iter().collect();
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ScanEvent::DriveInfo { .. })),
            "offline drive must not emit DriveInfo: {:?}",
            summary(&events)
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ScanEvent::DriveFailed { drive: 2, .. })),
            "offline drive must emit DriveFailed: {:?}",
            summary(&events)
        );
    }

    #[test]
    fn opted_in_internal_drive_emits_recycle_bin_and_drive_scoped_findings() {
        let base =
            std::env::temp_dir().join(format!("mopper-optin-internal-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let c_root = base.join("c");
        let d_root = base.join("d");

        let c_local = c_root.join("Local");
        let c_explorer = c_local.join("Microsoft").join("Windows").join("Explorer");
        fs::create_dir_all(&c_explorer).unwrap();
        fs::write(
            c_explorer.join("thumbcache_32.db"),
            vec![0u8; 2 * MB as usize],
        )
        .unwrap();

        let d_temp = d_root.join("Temp");
        fs::create_dir_all(&d_temp).unwrap();
        fs::write(d_temp.join("stale.tmp"), vec![0u8; 2 * MB as usize]).unwrap();

        let all_dirs = KnownDirs {
            local_appdata: Some(c_local),
            temp: Some(d_temp),
            ..Default::default()
        };
        let c_drive = Drive {
            root: c_root.clone(),
            label: "OS".into(),
            kind: DriveKind::Internal,
            total: 1 << 30,
            free: 1 << 29,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };

        let (mut cx, rx) = ctx(KnownDirs::default());
        opted_in_with(&mut cx, &all_dirs, 0, &c_drive, &|_| None);
        let events: Vec<ScanEvent> = rx.try_iter().collect();

        assert!(
            events
                .iter()
                .any(|e| matches!(e, ScanEvent::DriveDone { drive: 0, .. })),
            "expected DriveDone for internal drive rescan: {:?}",
            summary(&events)
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ScanEvent::RecycleBin { drive: 0, .. })),
            "expected RecycleBin for internal drive rescan: {:?}",
            summary(&events)
        );
        let findings: Vec<&Finding> = events
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Finding(f) => Some(f.as_ref()),
                _ => None,
            })
            .collect();
        assert!(
            !findings.is_empty(),
            "expected targeted findings for rescanned internal drive: {:?}",
            summary(&events)
        );
        for f in &findings {
            assert!(
                f.paths.iter().all(|p| p.starts_with(&c_root)),
                "finding on rescanned internal drive must stay scoped to c_root: {:?}",
                f.paths
            );
            assert!(
                !f.paths.iter().any(|p| p.starts_with(&d_root)),
                "finding must not touch other internal drive d_root: {:?}",
                f.paths
            );
        }

        // Failed walk on internal drive must skip RecycleBin and targeted findings.
        let missing = Drive {
            root: base.join("missing-internal"),
            label: "Missing".into(),
            kind: DriveKind::Internal,
            total: 1 << 30,
            free: 1 << 29,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };
        let (mut cx, rx) = ctx(KnownDirs::default());
        opted_in_with(&mut cx, &all_dirs, 1, &missing, &|_| None);
        let fail_events: Vec<ScanEvent> = rx.try_iter().collect();
        assert!(
            fail_events
                .iter()
                .any(|e| matches!(e, ScanEvent::DriveFailed { drive: 1, .. })),
            "expected DriveFailed for unreachable internal drive: {:?}",
            summary(&fail_events)
        );
        assert!(
            !fail_events
                .iter()
                .any(|e| matches!(e, ScanEvent::RecycleBin { .. } | ScanEvent::Finding(_))),
            "failed internal drive walk must skip RecycleBin and findings: {:?}",
            summary(&fail_events)
        );

        // Cancelled rescan on internal drive must skip RecycleBin and targeted findings.
        let (mut cx, rx) = ctx(KnownDirs::default());
        cx.cancel.store(true, Relaxed);
        opted_in_with(&mut cx, &all_dirs, 0, &c_drive, &|_| None);
        let cancel_events: Vec<ScanEvent> = rx.try_iter().collect();
        assert!(
            !cancel_events.iter().any(|e| matches!(
                e,
                ScanEvent::DriveDone { .. } | ScanEvent::RecycleBin { .. } | ScanEvent::Finding(_)
            )),
            "cancelled internal drive rescan must emit no DriveDone, RecycleBin, or Finding: {:?}",
            summary(&cancel_events)
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn rescanning_one_drive_still_knows_start_menu_apps_on_another_internal_drive() {
        let base = std::env::temp_dir().join(format!("mopper-optin-menus-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (c_root, d_root) = (base.join("c"), base.join("d"));
        let programdata = c_root.join("ProgramData");
        let menu = programdata.join("Microsoft/Windows/Start Menu/Programs");
        fs::create_dir_all(&menu).unwrap();
        fs::write(menu.join("Zqportable Tool.lnk"), b"x").unwrap();
        let local = d_root.join("Local");
        fs::create_dir_all(local.join("Zqportable Tool")).unwrap();
        fs::write(
            local.join("Zqportable Tool").join("data.bin"),
            vec![0u8; 3 * MB as usize],
        )
        .unwrap();
        let all = KnownDirs {
            local_appdata: Some(local),
            programdata: Some(programdata),
            ..Default::default()
        };
        let d_drive = Drive {
            root: d_root,
            label: "Data".into(),
            kind: DriveKind::Internal,
            total: 1 << 30,
            free: 1 << 29,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };
        // As after the first pass: known folders on every internal drive.
        let (mut cx, rx) = ctx(all.clone());
        // Twice, so one rescan can't lose the folders the next one needs.
        for _ in 0..2 {
            opted_in_with(&mut cx, &all, 1, &d_drive, &|_| None);
            let events: Vec<ScanEvent> = rx.try_iter().collect();
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, ScanEvent::InstalledApps(a)
                    if a.iter().any(|a| a.name == "Zqportable Tool"))),
                "the shortcut on C: must stay in the app list: {:?}",
                summary(&events)
            );
            assert!(
                !events.iter().any(|e| matches!(e, ScanEvent::Finding(f)
                    if f.group == Group::Leftovers)),
                "an app with a shortcut on C: is not a leftover: {:?}",
                summary(&events)
            );
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_drive_emits_drive_scoped_done_and_stopped_events() {
        let base = std::env::temp_dir().join(format!("mopper-drive-events-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let int = base.join("int");
        let usb = base.join("usb");
        fs::create_dir_all(int.join("Data")).unwrap();
        fs::create_dir_all(usb.join("Photos")).unwrap();
        fs::write(
            usb.join("Photos").join("img.bin"),
            vec![0u8; 2 * 1024 * 1024],
        )
        .unwrap();

        let drive = |root: PathBuf, kind| Drive {
            root,
            label: String::new(),
            kind,
            total: 1 << 30,
            free: 1 << 29,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };
        let (scan, h) = serving(
            vec![
                drive(int, DriveKind::Internal),
                drive(usb, DriveKind::Removable),
            ],
            KnownDirs::default(),
        );
        let _initial = until_done(&scan.events);

        // 1. Completing a per-drive scan emits DriveScanDone { drive: 1 } and never global Done/Stopped.
        scan.commands.send(Command::ScanDrive(1)).unwrap();
        let completed = until_drive_done(&scan.events, 1);
        assert!(
            completed
                .iter()
                .any(|e| matches!(e, ScanEvent::DriveDone { drive: 1, .. })),
            "expected DriveDone for drive 1: {:?}",
            summary(&completed)
        );
        assert!(
            !completed
                .iter()
                .any(|e| matches!(e, ScanEvent::Done | ScanEvent::Stopped)),
            "per-drive scan must not emit global Done/Stopped: {:?}",
            summary(&completed)
        );

        // 2. Stopping a per-drive scan emits DriveScanStopped { drive: 1 } and never global Done/Stopped.
        scan.cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        scan.commands.send(Command::ScanDrive(1)).unwrap();
        scan.commands.send(Command::Stop).unwrap();
        let start = Instant::now();
        let mut stopped_evs = Vec::new();
        let mut saw_drive_stopped = false;
        while !saw_drive_stopped {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "no DriveScanStopped(1) after {:?}",
                summary(&stopped_evs)
            );
            if let Ok(e) = scan.events.recv_timeout(Duration::from_millis(20)) {
                if matches!(e, ScanEvent::DriveScanStopped { drive: 1 }) {
                    saw_drive_stopped = true;
                } else {
                    stopped_evs.push(e);
                }
            }
        }
        assert!(
            !stopped_evs
                .iter()
                .any(|e| matches!(e, ScanEvent::Done | ScanEvent::Stopped)),
            "stopped per-drive scan must not emit global Done/Stopped: {:?}",
            summary(&stopped_evs)
        );

        drop(scan);
        h.join().unwrap();
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn measure_paths_max_depth_bounds_by_path_count() {
        assert_eq!(measure_paths_max_depth(1), 1);
        assert_eq!(measure_paths_max_depth(0), 0);
        assert_eq!(measure_paths_max_depth(2), 0);
        assert_eq!(measure_paths_max_depth(8), 0);
    }

    #[test]
    fn measure_paths_nested_folders_preserve_totals_and_inside() {
        let base =
            std::env::temp_dir().join(format!("mopper-measure-paths-depth-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        // Root A has depth-1 folders >= 1 MB with deeper >= 1 MB descendants,
        // plus a small depth-1 folder and a root file folded into other_bytes.
        let root_a = base.join("root_a");
        fs::create_dir_all(root_a.join("alpha/deep/leaf")).unwrap();
        fs::create_dir_all(root_a.join("beta/sub")).unwrap();
        fs::create_dir_all(root_a.join("small")).unwrap();
        let mb = MB as usize;
        fs::write(root_a.join("root.bin"), vec![0u8; 200_000]).unwrap();
        fs::write(root_a.join("small/tiny.bin"), vec![0u8; 100_000]).unwrap();
        fs::write(root_a.join("alpha/top.bin"), vec![0u8; mb]).unwrap();
        fs::write(root_a.join("alpha/deep/mid.bin"), vec![0u8; mb + 50_000]).unwrap();
        fs::write(
            root_a.join("alpha/deep/leaf/end.bin"),
            vec![0u8; mb + 10_000],
        )
        .unwrap();
        fs::write(root_a.join("beta/sub/data.bin"), vec![0u8; mb + 20_000]).unwrap();

        // Root B has a nested >= 1 MB folder for multi-path measurement.
        let root_b = base.join("root_b");
        fs::create_dir_all(root_b.join("nested/inner")).unwrap();
        fs::write(
            root_b.join("nested/inner/cache.bin"),
            vec![0u8; mb + 30_000],
        )
        .unwrap();

        let alpha_bytes = 3 * MB + 60_000;
        let beta_bytes = MB + 20_000;
        let other_a_bytes = 300_000;
        let total_a = alpha_bytes + beta_bytes + other_a_bytes;
        let total_b = MB + 30_000;

        let cancel = AtomicBool::new(false);
        let all_scope = WHOLE_FOLDER.scope;

        // Single-path call: depth-1 children >= 1 MB + "Files and small folders".
        let single = measure_paths(std::slice::from_ref(&root_a), all_scope, &cancel);
        assert_eq!(single.bytes, total_a);
        assert_eq!(single.files, 6);
        assert!(single.newest > 0);
        assert_eq!(single.per_path, vec![total_a]);
        assert_eq!(single.unreadable, 0);
        assert_eq!(single.too_new, 0);
        assert_eq!(
            single.inside,
            vec![
                ("alpha".to_string(), alpha_bytes),
                ("beta".to_string(), beta_bytes),
                ("Files and small folders".to_string(), other_a_bytes),
            ]
        );

        // Multi-path call (including an unreadable missing path): depth-0 labels only.
        let missing = base.join("does_not_exist");
        let multi = measure_paths(
            &[root_b.clone(), root_a.clone(), missing.clone()],
            all_scope,
            &cancel,
        );
        assert_eq!(multi.bytes, total_a + total_b);
        assert_eq!(multi.files, 7);
        assert!(multi.newest >= single.newest);
        assert_eq!(multi.per_path, vec![total_b, total_a, 0]);
        assert_eq!(multi.unreadable, 1);
        assert_eq!(multi.too_new, 0);
        assert_eq!(
            multi.inside,
            vec![
                (short_label(&root_a), total_a),
                (short_label(&root_b), total_b),
                (short_label(&missing), 0),
            ]
        );

        // Age-limited scope: freshly written files at all depths count in too_new.
        let aged_scope = Scope {
            min_age_days: 7,
            only_files: &[],
        };
        let aged_single = measure_paths(std::slice::from_ref(&root_a), aged_scope, &cancel);
        assert_eq!(aged_single.bytes, 0);
        assert_eq!(aged_single.files, 0);
        assert_eq!(aged_single.per_path, vec![0]);
        assert_eq!(aged_single.too_new, total_a);
        assert!(aged_single.inside.is_empty());

        let aged_multi = measure_paths(&[root_a, root_b], aged_scope, &cancel);
        assert_eq!(aged_multi.bytes, 0);
        assert_eq!(aged_multi.files, 0);
        assert_eq!(aged_multi.per_path, vec![0, 0]);
        assert_eq!(aged_multi.too_new, total_a + total_b);

        // Empty slice: zero totals and empty inside.
        let empty = measure_paths(&[], all_scope, &cancel);
        assert_eq!(empty.bytes, 0);
        assert_eq!(empty.files, 0);
        assert_eq!(empty.newest, 0);
        assert!(empty.per_path.is_empty());
        assert!(empty.inside.is_empty());
        assert_eq!(empty.unreadable, 0);
        assert_eq!(empty.too_new, 0);

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn walker_respects_measure_paths_max_depth_tree_shape() {
        let base =
            std::env::temp_dir().join(format!("mopper-walker-tree-shape-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("alpha/deep/leaf")).unwrap();
        fs::create_dir_all(base.join("beta/sub")).unwrap();
        let mb = MB as usize;
        fs::write(base.join("alpha/top.bin"), vec![0u8; mb]).unwrap();
        fs::write(base.join("alpha/deep/mid.bin"), vec![0u8; mb]).unwrap();
        fs::write(base.join("alpha/deep/leaf/end.bin"), vec![0u8; mb]).unwrap();
        fs::write(base.join("beta/sub/data.bin"), vec![0u8; mb]).unwrap();

        let cancel = AtomicBool::new(false);
        let walk_with = |max_depth: usize| {
            let counters = Counters::default();
            let w = Walker {
                cancel: &cancel,
                counters: &counters,
                keep_min: MB,
                max_depth,
                older_than: 0,
                denied: None,
            };
            w.walk(&base, "root".into())
        };

        let unbounded = walk_with(usize::MAX);
        assert_eq!(unbounded.children.len(), 2);
        assert!(
            !unbounded.children[0].children.is_empty(),
            "control walk should retain depth-2 children"
        );

        let depth_one = walk_with(measure_paths_max_depth(1));
        assert_eq!(depth_one.bytes, unbounded.bytes);
        assert_eq!(depth_one.files, unbounded.files);
        assert_eq!(depth_one.newest, unbounded.newest);
        assert_eq!(depth_one.children.len(), 2);
        for child in &depth_one.children {
            assert!(
                child.children.is_empty(),
                "depth-1 child '{}' must not retain deeper DirNodes at max_depth=1",
                child.name
            );
            assert_eq!(child.other_bytes, child.bytes);
        }

        let depth_zero = walk_with(measure_paths_max_depth(2));
        assert_eq!(depth_zero.bytes, unbounded.bytes);
        assert_eq!(depth_zero.files, unbounded.files);
        assert_eq!(depth_zero.newest, unbounded.newest);
        assert!(
            depth_zero.children.is_empty(),
            "root must not retain children at max_depth=0"
        );
        assert_eq!(depth_zero.other_bytes, depth_zero.bytes);

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn targeted_emits_installed_apps_after_fast_cache_and_before_slow_recursive_caches() {
        let base =
            std::env::temp_dir().join(format!("mopper-overlap-discovery-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        let local = base.join("Local");
        let explorer = local.join("Microsoft").join("Windows").join("Explorer");
        let inet = local.join("Microsoft").join("Windows").join("INetCache");
        let orphan = local.join("OrphanStudio");

        // Fast `only_files` rule (`thumbnails`).
        fs::create_dir_all(&explorer).unwrap();
        fs::write(
            explorer.join("thumbcache_32.db"),
            vec![0u8; 2 * MB as usize],
        )
        .unwrap();

        // Slow recursive cache rule (`inetcache`) with enough nested directories to take
        // noticeably longer than in-memory/fast app discovery.
        for i in 0..40 {
            for j in 0..10 {
                let d = inet.join(format!("c{i:02}")).join(format!("s{j:02}"));
                fs::create_dir_all(&d).unwrap();
                fs::write(d.join("f.dat"), vec![0u8; 4 * 1024]).unwrap();
            }
        }

        // Unowned leftover candidate folder (> 1 MB).
        fs::create_dir_all(&orphan).unwrap();
        fs::write(orphan.join("data.bin"), vec![0u8; 2 * MB as usize]).unwrap();

        let (cx, rx) = ctx(KnownDirs {
            local_appdata: Some(local.clone()),
            ..Default::default()
        });
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        pool.install(|| {
            targeted_with(
                &cx,
                |_| {
                    vec![platform::InstalledApp {
                        name: "InstalledTool".into(),
                        publisher: "Acme".into(),
                        source: platform::AppSource::Programs,
                        removable: true,
                        ..Default::default()
                    }]
                },
                |cx| leftovers::candidates_cancellable(&cx.dirs, &cx.cancel),
            );
        });

        let events: Vec<ScanEvent> = rx.try_iter().collect();
        fs::remove_dir_all(&base).unwrap();

        let idx_fast = events
            .iter()
            .position(|e| matches!(e, ScanEvent::Finding(f) if f.rule == Some("thumbnails")))
            .expect("expected fast thumbnails finding");
        let idx_apps = events
            .iter()
            .position(|e| matches!(e, ScanEvent::InstalledApps(a) if a.len() == 1 && a[0].name == "InstalledTool"))
            .expect("expected InstalledApps event");
        let idx_recursive = events
            .iter()
            .position(|e| matches!(e, ScanEvent::Finding(f) if f.rule == Some("inetcache")))
            .expect("expected slow inetcache finding");
        let idx_compare_phase = events
            .iter()
            .position(|e| matches!(e, ScanEvent::Phase(p) if p == "Comparing app folders with installed programs"))
            .expect("expected leftover comparison phase");
        let idx_leftover = events
            .iter()
            .position(|e| matches!(e, ScanEvent::Finding(f) if f.group == Group::Leftovers && f.title == "OrphanStudio"))
            .expect("expected OrphanStudio leftover finding");

        assert!(
            idx_fast < idx_apps,
            "InstalledApps must arrive after fast cache rules (fast={idx_fast}, apps={idx_apps})"
        );
        assert!(
            idx_apps < idx_recursive,
            "InstalledApps must arrive before slow recursive caches finish (apps={idx_apps}, recursive={idx_recursive})"
        );
        assert!(
            idx_recursive < idx_compare_phase,
            "leftover comparison phase must wait for recursive caches (recursive={idx_recursive}, phase={idx_compare_phase})"
        );
        assert!(
            idx_compare_phase < idx_leftover,
            "leftover findings must emit after comparison phase (phase={idx_compare_phase}, leftover={idx_leftover})"
        );
    }

    #[test]
    fn targeted_suppresses_installed_apps_and_leftovers_when_cancelled() {
        let base =
            std::env::temp_dir().join(format!("mopper-overlap-cancel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        fs::create_dir_all(local.join("OrphanStudio")).unwrap();
        fs::write(
            local.join("OrphanStudio").join("data.bin"),
            vec![0u8; 2 * MB as usize],
        )
        .unwrap();

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();

        // 1. Cancelled before targeted starts: discovery must not run at all.
        let (cx, rx) = ctx(KnownDirs {
            local_appdata: Some(local.clone()),
            ..Default::default()
        });
        cx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let ran_apps = AtomicBool::new(false);
        let ran_candidates = AtomicBool::new(false);
        pool.install(|| {
            targeted_with(
                &cx,
                |_| {
                    ran_apps.store(true, std::sync::atomic::Ordering::Relaxed);
                    Vec::new()
                },
                |_| {
                    ran_candidates.store(true, std::sync::atomic::Ordering::Relaxed);
                    Vec::new()
                },
            );
        });
        assert!(!ran_apps.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!ran_candidates.load(std::sync::atomic::Ordering::Relaxed));
        let events: Vec<ScanEvent> = rx.try_iter().collect();
        assert!(!events
            .iter()
            .any(|e| matches!(e, ScanEvent::InstalledApps(_))));
        assert!(!events
            .iter()
            .any(|e| matches!(e, ScanEvent::Finding(f) if f.group == Group::Leftovers)));

        // 2. Cancelled during overlapped discovery: InstalledApps and leftovers must be suppressed.
        let (cx, rx) = ctx(KnownDirs {
            local_appdata: Some(local),
            ..Default::default()
        });
        pool.install(|| {
            targeted_with(
                &cx,
                |cx| {
                    cx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    vec![platform::InstalledApp {
                        name: "ShouldNotEmit".into(),
                        ..Default::default()
                    }]
                },
                |cx| leftovers::candidates_cancellable(&cx.dirs, &cx.cancel),
            );
        });
        let events: Vec<ScanEvent> = rx.try_iter().collect();
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ScanEvent::InstalledApps(_))),
            "InstalledApps must be suppressed when cancelled during discovery"
        );
        assert!(
            !events.iter().any(
                |e| matches!(e, ScanEvent::Phase(p) if p == "Comparing app folders with installed programs")
            ),
            "leftover comparison phase must be suppressed when cancelled"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ScanEvent::Finding(f) if f.group == Group::Leftovers)),
            "leftover findings must be suppressed when cancelled"
        );

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn targeted_overlap_improves_installed_apps_and_wall_time_benchmark() {
        let base =
            std::env::temp_dir().join(format!("mopper-overlap-bench-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        // 1. Multi-root filesystem fixture for shortcuts + candidates I/O.
        let roaming = base.join("Roaming");
        let local = base.join("Local");
        let programs = local.join("Programs");
        let programdata = base.join("ProgramData");
        let pf = base.join("Program Files");
        let pf86 = base.join("Program Files (x86)");
        let roots = [&roaming, &local, &programs, &programdata, &pf, &pf86];
        for r in roots {
            fs::create_dir_all(r).unwrap();
            for i in 0..80 {
                fs::create_dir_all(r.join(format!("BenchApp_{i:03}"))).unwrap();
            }
        }
        let rel = Path::new("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");
        for (root, suite) in [(&roaming, "SuiteU"), (&programdata, "SuiteC")] {
            let dir = root.join(&rel).join(suite);
            fs::create_dir_all(&dir).unwrap();
            for i in 0..120 {
                fs::write(dir.join(format!("Tool_{suite}_{i:03}.lnk")), b"").unwrap();
            }
        }

        // Fast cache rule + slow recursive cache rule.
        let explorer = local.join("Microsoft").join("Windows").join("Explorer");
        let inet = local.join("Microsoft").join("Windows").join("INetCache");
        fs::create_dir_all(&explorer).unwrap();
        fs::write(
            explorer.join("thumbcache_32.db"),
            vec![0u8; 2 * MB as usize],
        )
        .unwrap();
        for i in 0..30 {
            for j in 0..10 {
                let d = inet.join(format!("c{i:02}")).join(format!("s{j:02}"));
                fs::create_dir_all(&d).unwrap();
                fs::write(d.join("f.dat"), vec![0u8; 4 * 1024]).unwrap();
            }
        }

        let dirs = KnownDirs {
            appdata: Some(roaming),
            local_appdata: Some(local),
            programdata: Some(programdata),
            program_files: Some(pf),
            program_files_x86: Some(pf86),
            ..Default::default()
        };

        let pool1 = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let pool4 = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();

        // Warm OS dentry cache.
        let _ = leftovers::shortcuts(&dirs);
        let _ = leftovers::candidates(&dirs);

        // Measure shortcuts + candidates I/O: 1 thread vs 4 threads.
        let t0 = Instant::now();
        let (s1, c1) =
            pool1.install(|| (leftovers::shortcuts(&dirs), leftovers::candidates(&dirs)));
        let io_serial = t0.elapsed();

        let t0 = Instant::now();
        let (s4, c4) = pool4.install(|| {
            rayon::join(
                || leftovers::shortcuts(&dirs),
                || leftovers::candidates(&dirs),
            )
        });
        let io_parallel = t0.elapsed();
        assert_eq!(s1.len(), s4.len());
        assert_eq!(c1.len(), c4.len());

        // Measure targeted: serial baseline (caches then discovery) vs overlapped targeted_with.
        let sim_apps = |_cx: &Ctx| {
            std::thread::sleep(Duration::from_millis(25));
            leftovers::shortcuts(&dirs)
        };
        let sim_cands = |_cx: &Ctx| {
            std::thread::sleep(Duration::from_millis(15));
            leftovers::candidates(&dirs)
        };

        let (cx_s, rx_s) = ctx(dirs.clone());
        let t_serial = Instant::now();
        let mut serial_fast = Duration::ZERO;
        let mut serial_apps = Duration::ZERO;
        pool4.install(|| {
            let claimed = caches(&cx_s);
            let apps = sim_apps(&cx_s);
            cx_s.send(ScanEvent::InstalledApps(apps.clone()));
            let raw_cands = sim_cands(&cx_s);
            app_leftovers_from(&cx_s, &claimed, apps, raw_cands);
        });
        let serial_total = t_serial.elapsed();
        for ev in rx_s.try_iter() {
            if matches!(ev, ScanEvent::Finding(ref f) if f.rule == Some("thumbnails"))
                && serial_fast.is_zero()
            {
                serial_fast = serial_total;
            }
            if matches!(ev, ScanEvent::InstalledApps(_)) {
                serial_apps = serial_total;
            }
        }

        let (cx_o, rx_o) = ctx(dirs.clone());
        let t_overlap = Instant::now();
        let (fast_time, apps_time, overlap_total) = std::thread::scope(|s| {
            let reader = s.spawn(move || {
                let mut fast_t = Duration::ZERO;
                let mut apps_t = Duration::ZERO;
                while let Ok(ev) = rx_o.recv() {
                    if matches!(ev, ScanEvent::Finding(ref f) if f.rule == Some("thumbnails"))
                        && fast_t.is_zero()
                    {
                        fast_t = t_overlap.elapsed();
                    }
                    if matches!(ev, ScanEvent::InstalledApps(_)) && apps_t.is_zero() {
                        apps_t = t_overlap.elapsed();
                    }
                }
                (fast_t, apps_t)
            });
            pool4.install(|| {
                targeted_with(&cx_o, sim_apps, sim_cands);
            });
            let total = t_overlap.elapsed();
            drop(cx_o);
            let (fast_t, apps_t) = reader.join().unwrap();
            (fast_t, apps_t, total)
        });

        eprintln!(
            "OVERLAP BENCH: io_serial={io_serial:?} io_parallel={io_parallel:?} | \
             serial_total={serial_total:?} overlap_total={overlap_total:?} | \
             fast_finding={fast_time:?} installed_apps={apps_time:?}"
        );
        assert!(
            fast_time < Duration::from_secs(1),
            "fast cache finding regressed: {fast_time:?}"
        );
        assert!(
            apps_time <= overlap_total,
            "InstalledApps must arrive within targeted wall time"
        );
        let _ = (serial_fast, serial_apps);

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn known_dirs_event_precedes_drives_on_initial_scan_and_rescan() {
        let base =
            std::env::temp_dir().join(format!("mopper-known-dirs-order-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let dirs = KnownDirs {
            downloads: Some(base.join("RedirectedDownloads")),
            local_appdata: Some(base.join("Local")),
            ..Default::default()
        };
        let drive = Drive {
            root: base.clone(),
            label: "Test".into(),
            kind: DriveKind::Internal,
            total: 1 << 30,
            free: 1 << 20,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };
        let (scan, h) = serving(vec![drive], dirs.clone());

        let first = until_done(&scan.events);
        let kd_pos = first
            .iter()
            .position(|e| matches!(e, ScanEvent::KnownDirs(_)))
            .expect("initial scan must emit ScanEvent::KnownDirs");
        let drives_pos = first
            .iter()
            .position(|e| matches!(e, ScanEvent::Drives(_)))
            .expect("initial scan must emit ScanEvent::Drives");
        assert!(
            kd_pos < drives_pos,
            "ScanEvent::KnownDirs must precede ScanEvent::Drives: {:?}",
            summary(&first)
        );
        match &first[kd_pos] {
            ScanEvent::KnownDirs(got) => assert_eq!(got.downloads, dirs.downloads),
            other => panic!("expected KnownDirs, got {other:?}"),
        }

        scan.commands.send(Command::Rescan).unwrap();
        let second = until_done(&scan.events);
        let restarted_pos = second
            .iter()
            .position(|e| matches!(e, ScanEvent::Restarted))
            .expect("rescan must emit ScanEvent::Restarted");
        let kd_pos2 = second
            .iter()
            .position(|e| matches!(e, ScanEvent::KnownDirs(_)))
            .expect("rescan must emit ScanEvent::KnownDirs");
        let drives_pos2 = second
            .iter()
            .position(|e| matches!(e, ScanEvent::Drives(_)))
            .expect("rescan must emit ScanEvent::Drives");
        assert!(
            restarted_pos < kd_pos2 && kd_pos2 < drives_pos2,
            "rescan order must be Restarted -> KnownDirs -> Drives: {:?}",
            summary(&second)
        );

        drop(scan);
        h.join().unwrap();
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn rescan_drive_tree_rewalks_drive_refreshes_space_and_skips_targeted_findings() {
        let base =
            std::env::temp_dir().join(format!("mopper-rescan-drive-tree-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let c_root = base.join("C");
        let d_root = base.join("D");
        let local_appdata = c_root.join("AppData").join("Local");
        let explorer = local_appdata
            .join("Microsoft")
            .join("Windows")
            .join("Explorer");
        let d_games = d_root.join("Games");
        fs::create_dir_all(&explorer).unwrap();
        fs::create_dir_all(&d_games).unwrap();
        // > 1 MiB thumbnail cache on C: that `targeted` would normally report as a Finding.
        fs::write(
            explorer.join("thumbcache_256.db"),
            vec![1u8; 2 * 1024 * 1024],
        )
        .unwrap();
        // Two files on D: totaling > 2 MiB.
        fs::write(d_games.join("a.bin"), vec![2u8; 1500 * 1024]).unwrap();
        fs::write(d_games.join("b.bin"), vec![3u8; 1500 * 1024]).unwrap();

        let dirs = KnownDirs {
            local_appdata: Some(local_appdata),
            ..Default::default()
        };
        let c_drive = Drive {
            root: c_root.clone(),
            label: "System".into(),
            kind: DriveKind::Internal,
            total: 100 * 1024 * 1024,
            free: 10 * 1024 * 1024,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };
        let d_drive = Drive {
            root: d_root.clone(),
            label: "Data".into(),
            kind: DriveKind::Internal,
            total: 200 * 1024 * 1024,
            free: 20 * 1024 * 1024,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };

        // 1. Direct unit check of `rescan_drive_tree_with`: emits DriveSpace + tree events, zero Findings.
        let (cx, rx) = ctx(dirs.clone());
        rescan_drive_tree_with(&cx, 0, &c_drive, &|_| Some(777_000_000), &|_| 42_000);
        let evs: Vec<ScanEvent> = rx.try_iter().collect();
        assert!(
            evs.iter().any(|e| matches!(
                e,
                ScanEvent::DriveSpace {
                    drive: 0,
                    free: 777_000_000,
                    recycle_bin: Some(42_000)
                }
            )),
            "expected DriveSpace event, got: {:?}",
            summary(&evs)
        );
        assert!(
            evs.iter()
                .any(|e| matches!(e, ScanEvent::DriveDone { drive: 0, .. })),
            "expected DriveDone for drive 0, got: {:?}",
            summary(&evs)
        );
        assert!(
            !evs.iter().any(|e| matches!(e, ScanEvent::Finding(_))),
            "rescan_drive_tree must not emit duplicate Finding events: {:?}",
            summary(&evs)
        );

        // 2. End-to-end `Command::RescanDriveTree(1)` through `serve`:
        //    re-walks only D:, reflects deleted file, emits DriveSpace and DriveScanDone,
        //    leaves C: untouched, and emits zero Finding events.
        let (tx, events) = channel();
        let (commands, cmd_rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Progress::default());
        let serve_cx = Ctx {
            tx: Mutex::new(tx),
            repaint: Arc::new(|| {}),
            cancel: cancel.clone(),
            shutdown: shutdown.clone(),
            progress: progress.clone(),
            dirs: KnownDirs::default(),
        };
        let ds_init = vec![c_drive, d_drive];
        let dirs_init = dirs;
        let handle = std::thread::spawn(move || {
            serve(
                serve_cx,
                cmd_rx,
                move || ds_init.clone(),
                move || dirs_init.clone(),
            );
        });

        let initial = until_done(&events);
        assert!(
            initial.iter().any(|e| matches!(e, ScanEvent::Finding(_))),
            "initial pass should find C: thumbnail cache"
        );

        // Delete one 1.5 MiB file on D: and trigger single-drive rescan for D: (index 1).
        fs::remove_file(d_games.join("b.bin")).unwrap();
        commands.send(Command::RescanDriveTree(1)).unwrap();
        let rescan_evs = until_drive_done(&events, 1);

        assert!(
            !rescan_evs
                .iter()
                .any(|e| matches!(e, ScanEvent::Finding(_))),
            "single-drive rescan must never duplicate findings: {:?}",
            summary(&rescan_evs)
        );
        assert!(
            !rescan_evs.iter().any(|e| matches!(
                e,
                ScanEvent::DriveChild { drive: 0, .. }
                    | ScanEvent::DriveRootFiles { drive: 0, .. }
                    | ScanEvent::DriveDone { drive: 0, .. }
                    | ScanEvent::DriveSpace { drive: 0, .. }
            )),
            "single-drive rescan of D: must not touch C:: {:?}",
            summary(&rescan_evs)
        );
        let d_games_bytes = rescan_evs.iter().find_map(|e| match e {
            ScanEvent::DriveChild { drive: 1, node } if node.name == "Games" => Some(node.bytes),
            _ => None,
        });
        assert_eq!(
            d_games_bytes,
            Some(1500 * 1024),
            "D:\\Games size must reflect deleted file: {:?}",
            summary(&rescan_evs)
        );
        assert!(
            rescan_evs
                .iter()
                .any(|e| matches!(e, ScanEvent::DriveSpace { drive: 1, .. })),
            "single-drive rescan must emit DriveSpace for drive 1: {:?}",
            summary(&rescan_evs)
        );

        shutdown.store(true, Relaxed);
        cancel.store(true, Relaxed);
        drop(commands);
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&base);
    }

    mod unmeasured_cache_leftover_tests {
        use super::*;

        #[test]
        fn unmeasured_cache_inside_user_data_does_not_inflate_personal_or_block_recycle() {
            let base = std::env::temp_dir().join(format!(
                "mopper-leftover-unmeasured-userdata-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&base);
            #[cfg(not(windows))]
            fs::create_dir_all(base.join(platform::TEST_BIN)).unwrap();
            let local = base.join("Local");
            let app = local.join("ZzqBrowserLeftover");

            // Non-personal leftovers that cleanup should recycle.
            let data = app.join("Data");
            fs::create_dir_all(&data).unwrap();
            fs::write(app.join("app.bin"), vec![0u8; 400]).unwrap();
            fs::write(data.join("state.bin"), vec![0u8; 600]).unwrap();

            // Personal folder (`User Data`) containing real profile data plus an
            // unmeasured (`None`) cache much larger than the non-personal leftovers.
            let user_data = app.join("User Data");
            let nested_cache = user_data.join("Default").join("Cache");
            fs::create_dir_all(&nested_cache).unwrap();
            fs::write(user_data.join("profile.db"), vec![0u8; 1_000]).unwrap();
            fs::write(nested_cache.join("chunk.bin"), vec![0u8; 5_000]).unwrap();

            let dirs = KnownDirs {
                local_appdata: Some(local),
                ..Default::default()
            };
            let cand = leftovers::Candidate {
                name: "ZzqBrowserLeftover".into(),
                path: app.clone(),
                place: "AppData\\Local",
            };
            let cancel = AtomicBool::new(false);
            let mut f = leftover_finding(
                &cand,
                &[],
                &[(nested_cache.clone(), None)],
                &dirs,
                &cancel,
                0,
            )
            .expect("leftover finding");

            // Non-cache bytes: 400 (app.bin) + 600 (Data/state.bin) + 1_000 (User Data/profile.db) = 2_000.
            assert_eq!(f.bytes, 2_000);
            assert_eq!(f.files, 3);
            assert_eq!(f.exclude, vec![nested_cache.clone()]);
            assert_eq!(f.personal.len(), 1, "personal: {:?}", f.personal);
            assert_eq!(f.personal[0].path, user_data);
            assert_eq!(f.personal[0].bytes, 1_000);
            assert_eq!(f.reclaimable(), 1_000);
            assert!(
                f.inside
                    .iter()
                    .any(|(name, bytes)| name == "User Data" && *bytes == 1_000),
                "User Data size in inside must exclude unmeasured cache: {:?}",
                f.inside
            );
            assert!(
                f.inside
                    .iter()
                    .any(|(name, bytes)| name == "Data" && *bytes == 600),
                "{:?}",
                f.inside
            );
            assert!(
                f.inside
                    .iter()
                    .any(|(name, bytes)| name == "Files" && *bytes == 400),
                "{:?}",
                f.inside
            );
            let expected_cache_note = amount(5_000);
            assert!(
                f.evidence
                    .iter()
                    .any(|e| e.contains(&expected_cache_note)
                        && e.contains("Caches & temporary files")),
                "evidence should report unmeasured cache size ({}): {:?}",
                expected_cache_note,
                f.evidence
            );

            // Advance measured_at past freshly created files without sleeping so
            // CleanBatch::clean_logged treats them as unchanged and tests the budget guard.
            f.measured_at = f.measured_at.saturating_add(60);
            let log = Mutex::new(crate::clean::Log::default());
            let receipt = crate::clean::CleanBatch::new()
                .clean_logged(&f, &dirs, &base, &log, &cancel)
                .expect("clean_logged should succeed");

            assert!(
                receipt.changed.is_empty(),
                "non-personal leftovers must not be skipped by budget guard: {:?}",
                receipt.changed
            );
            assert_eq!(
                receipt.recycled.bytes, 1_000,
                "expected 1_000 B of non-personal leftovers recycled, got: {:?}",
                receipt
            );
            assert!(!app.join("app.bin").exists());
            assert!(!data.join("state.bin").exists());
            assert!(
                user_data.join("profile.db").exists(),
                "personal data must stay kept"
            );
            assert!(
                nested_cache.join("chunk.bin").exists(),
                "excluded cache must stay untouched"
            );

            let _ = fs::remove_dir_all(&base);
        }

        #[test]
        fn unmeasured_cache_inside_profiles_and_edge_cases() {
            let base = std::env::temp_dir().join(format!(
                "mopper-leftover-unmeasured-edges-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&base);
            let local = base.join("Local");
            let app = local.join("ZzqProfileEdgeApp");

            let profiles = app.join("Profiles");
            let outer_cache = profiles.join("p1").join("cache2");
            let nested_none_cache = outer_cache.join("entries");
            let nested_some_cache = outer_cache.join("gpu");
            fs::create_dir_all(&nested_none_cache).unwrap();
            fs::create_dir_all(&nested_some_cache).unwrap();
            fs::write(app.join("top.bin"), vec![0u8; 300]).unwrap();
            fs::write(profiles.join("prefs.js"), vec![0u8; 700]).unwrap();
            fs::write(outer_cache.join("index.bin"), vec![0u8; 1_000]).unwrap();
            fs::write(nested_none_cache.join("a.dat"), vec![0u8; 2_000]).unwrap();
            fs::write(nested_some_cache.join("shader.bin"), vec![0u8; 4_000]).unwrap();

            let dirs = KnownDirs {
                local_appdata: Some(local),
                ..Default::default()
            };
            let cand = leftovers::Candidate {
                name: "ZzqProfileEdgeApp".into(),
                path: app.clone(),
                place: "AppData\\Local",
            };
            let cancel = AtomicBool::new(false);

            // Duplicate None cache, nested None-in-None, and Some-in-None:
            // in_caches must count each cache once: 1_000 + 2_000 (outer excl gpu) + 4_000 (gpu) = 7_000.
            let listed = vec![
                (outer_cache.clone(), None),
                (outer_cache.clone(), None),
                (nested_none_cache.clone(), None),
                (nested_some_cache.clone(), Some(4_000)),
            ];
            let f =
                leftover_finding(&cand, &[], &listed, &dirs, &cancel, 0).expect("leftover finding");

            assert_eq!(f.bytes, 1_000);
            assert_eq!(f.files, 2);
            assert_eq!(f.personal.len(), 1);
            assert_eq!(f.personal[0].path, profiles);
            assert_eq!(f.personal[0].bytes, 700);
            assert_eq!(f.reclaimable(), 300);
            let expected_cache_note = amount(7_000);
            assert!(
                f.evidence
                    .iter()
                    .any(|e| e.contains(&expected_cache_note)
                        && e.contains("Caches & temporary files")),
                "deduplicated cache total ({}) expected in evidence: {:?}",
                expected_cache_note,
                f.evidence
            );

            // Below min_bytes: returns None without walking the None cache.
            let listed_below_start = crate::walk::LISTED.lock().unwrap().len();
            let below = leftover_finding(
                &cand,
                &[],
                &[(outer_cache.clone(), None)],
                &dirs,
                &cancel,
                10_000,
            );
            let listed_below: Vec<PathBuf> = crate::walk::LISTED.lock().unwrap()
                [listed_below_start..]
                .iter()
                .filter(|p| is_within(p, &outer_cache))
                .cloned()
                .collect();
            assert!(below.is_none());
            assert!(
                listed_below.is_empty(),
                "below-min_bytes leftover must not walk None caches: {:?}",
                listed_below
            );

            // Candidate root matching a None cache: returns None without listing c.path.
            let listed_root_start = crate::walk::LISTED.lock().unwrap().len();
            let root_none = leftover_finding(&cand, &[], &[(app.clone(), None)], &dirs, &cancel, 0);
            let listed_root: Vec<PathBuf> = crate::walk::LISTED.lock().unwrap()
                [listed_root_start..]
                .iter()
                .filter(|p| is_within(p, &app))
                .cloned()
                .collect();
            assert!(root_none.is_none());
            assert!(
                listed_root.is_empty(),
                "root matching a None cache must not be listed: {:?}",
                listed_root
            );

            let _ = fs::remove_dir_all(&base);
        }
    }

    mod anchored_age_cutoff_tests {
        use super::*;
        use std::time::{Duration, UNIX_EPOCH};

        fn set_mtime(path: &Path, unix_secs: u64) {
            let when = UNIX_EPOCH + Duration::from_secs(unix_secs);
            let times = fs::FileTimes::new().set_modified(when);
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(times)
                .unwrap();
        }

        fn temp_dir(tag: &str) -> PathBuf {
            let base = std::env::temp_dir().join(format!(
                "mopper-scanner-anchored-{tag}-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&base);
            fs::create_dir_all(&base).unwrap();
            base
        }

        #[test]
        fn measure_paths_at_anchors_directory_walk_to_measured_at() {
            let base = temp_dir("dir-walk");
            let old = base.join("old.tmp");
            let crossed = base.join("crossed.tmp");
            fs::write(&old, vec![b'a'; 100]).unwrap();
            fs::write(&crossed, vec![b'b'; 200]).unwrap();

            let base_mtime = crate::model::unix_secs(fs::metadata(&old).unwrap().modified());
            set_mtime(&crossed, base_mtime + 2 * 86_400);

            let scope = Scope {
                min_age_days: 7,
                only_files: &[],
            };
            let cancel = AtomicBool::new(false);

            // At base_mtime + 8d, cutoff is base_mtime + 1d: only `old.tmp` qualifies.
            let at_t0 = measure_paths_at(
                std::slice::from_ref(&base),
                scope,
                base_mtime + 8 * 86_400,
                &cancel,
            );
            assert_eq!(at_t0.files, 1);
            assert_eq!(at_t0.bytes, 100);
            assert_eq!(at_t0.too_new, 200);

            // At base_mtime + 10d, cutoff is base_mtime + 3d: both files qualify.
            let at_t1 = measure_paths_at(
                std::slice::from_ref(&base),
                scope,
                base_mtime + 10 * 86_400,
                &cancel,
            );
            assert_eq!(at_t1.files, 2);
            assert_eq!(at_t1.bytes, 300);
            assert_eq!(at_t1.too_new, 0);

            let _ = fs::remove_dir_all(&base);
        }

        #[test]
        fn measure_paths_at_anchors_only_files_to_measured_at() {
            let base = temp_dir("only-files");
            let old = base.join("thumbcache_old.db");
            let crossed = base.join("thumbcache_crossed.db");
            fs::write(&old, vec![b'a'; 100]).unwrap();
            fs::write(&crossed, vec![b'b'; 200]).unwrap();

            let base_mtime = crate::model::unix_secs(fs::metadata(&old).unwrap().modified());
            set_mtime(&crossed, base_mtime + 2 * 86_400);

            let scope = Scope {
                min_age_days: 7,
                only_files: &["thumbcache_"],
            };
            let cancel = AtomicBool::new(false);

            let at_t0 = measure_paths_at(
                std::slice::from_ref(&base),
                scope,
                base_mtime + 8 * 86_400,
                &cancel,
            );
            assert_eq!(at_t0.files, 1);
            assert_eq!(at_t0.bytes, 100);
            assert_eq!(at_t0.seen, vec![("thumbcache_old.db".into(), 100)]);

            let at_t1 = measure_paths_at(
                std::slice::from_ref(&base),
                scope,
                base_mtime + 10 * 86_400,
                &cancel,
            );
            assert_eq!(at_t1.files, 2);
            assert_eq!(at_t1.bytes, 300);

            let _ = fs::remove_dir_all(&base);
        }

        #[test]
        fn measure_paths_at_small_measured_at_never_disables_age_filter() {
            let base = temp_dir("small-ts");
            fs::write(base.join("sample.tmp"), vec![b'x'; 64]).unwrap();

            let scope = Scope {
                min_age_days: 7,
                only_files: &[],
            };
            let cancel = AtomicBool::new(false);
            let sized = measure_paths_at(std::slice::from_ref(&base), scope, 100, &cancel);
            assert_eq!(sized.files, 0);
            assert_eq!(sized.bytes, 0);

            let _ = fs::remove_dir_all(&base);
        }
    }

    mod broad_install_location_leftovers_tests {
        use super::*;

        #[test]
        fn broad_install_location_app_does_not_hide_unrelated_leftover_in_scan() {
            let base = std::env::temp_dir()
                .join(format!("mopper-scanner-broad-loc-{}", std::process::id()));
            let _ = fs::remove_dir_all(&base);

            let pf = base.join("Program Files");
            let orphan = pf.join("ZzqOrphanApp");
            let broad_own = pf.join("ZzqBroadSuite");
            let specific_own = pf.join("ZzqSpecificApp");
            for d in [&orphan, &broad_own, &specific_own] {
                fs::create_dir_all(d).unwrap();
                fs::write(d.join("payload.bin"), vec![0u8; MB as usize + 1024]).unwrap();
            }

            let dirs = KnownDirs {
                program_files: Some(pf.clone()),
                userprofile: Some(base.clone()),
                ..Default::default()
            };
            let apps = vec![
                platform::InstalledApp {
                    name: "ZzqBroadSuite".into(),
                    publisher: "ZzqBroadCorp".into(),
                    location: Some(pf.clone()),
                    ..Default::default()
                },
                platform::InstalledApp {
                    name: "ZzqSpecificTool".into(),
                    publisher: "ZzqSpecificCorp".into(),
                    location: Some(specific_own.clone()),
                    ..Default::default()
                },
            ];
            let raw_candidates = leftovers::candidates(&dirs);
            let (cx, rx) = ctx(dirs);
            app_leftovers_from(&cx, &[], apps, raw_candidates);
            drop(cx);

            let findings: Vec<Finding> = rx
                .try_iter()
                .filter_map(|e| match e {
                    ScanEvent::Finding(f) => Some(*f),
                    _ => None,
                })
                .collect();

            let orphan_finding = findings
                .iter()
                .find(|f| f.paths[0] == orphan)
                .expect("unrelated leftover must appear despite broad InstallLocation app");
            assert_eq!(orphan_finding.group, Group::Leftovers);
            assert_eq!(orphan_finding.confidence, Confidence::Possible);
            assert!(!orphan_finding.default_selected());

            assert!(
                !findings.iter().any(|f| f.paths[0] == broad_own),
                "broad-root app's own folder must still be owned by name"
            );
            assert!(
                !findings.iter().any(|f| f.paths[0] == specific_own),
                "specific-location app's folder must still be owned by location"
            );

            let _ = fs::remove_dir_all(&base);
        }
    }
}
