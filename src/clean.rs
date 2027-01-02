//! The only code in Mopper that deletes or recycles anything (decisions 10,
//! 24 and 25).
//!
//! Mopper cleans a finding only when it comes from a catalog rule whose
//! `cleanup` switch is on, with the disposition that rule allows: data the
//! app or Windows rebuilds is deleted for good, everything else goes to the
//! Recycle Bin (decision 10). At the moment of cleaning it checks again
//! everything the scan relied on:
//!
//! 1. the finding comes from that rule, with the rule's scope and action;
//! 2. each folder is still one the rule points to on this PC (for Chromium
//!    caches and app leftovers: still found the same way, and a leftover
//!    still matches no installed app), and it and every folder above it,
//!    from the drive down, is a real folder, not a link to somewhere else;
//! 3. no program that uses the data is running: the rule's own list, a known
//!    Chromium app's browser, or for a leftover any program running from
//!    inside the folder;
//! 4. on Windows the folder is then held open so that, until cleaning ends,
//!    nobody can move, delete or replace it or (on NTFS) a folder above it,
//!    and Windows is asked where the open folder really is: if that isn't the
//!    expected path, nothing is cleaned. Every subfolder is held the same way
//!    while Mopper works inside it;
//! 5. only what the scan measured is cleaned, and never more bytes than it
//!    showed: for rules that name files (the thumbnail cache), only files
//!    with names the scan measured and no bigger than then; for whole
//!    folders, only plain files created and last changed before the scan
//!    measured them, up to the measured total. Links are never followed and
//!    never deleted. Cloud-only files (OneDrive) are never touched;
//! 6. on Windows each file deleted for good is opened (without following
//!    links, and without letting anyone else write to, rename or delete it
//!    while it is open), checked through that handle — a plain file, only one
//!    name, still in that folder, small and old enough — and deleted through
//!    the same handle;
//! 7. recycling goes through Windows' own Recycle Bin (the shell's
//!    IFileOperation). Before Windows removes an item it says whether it can
//!    recycle it; if it can't (too big for the Bin, or the Bin is turned off
//!    for that drive), Mopper stops that item, so nothing meant for the Bin is
//!    ever deleted for good. Hard-linked files are left in place, and every
//!    item is re-verified inside `PreDeleteItem` right before deletion so
//!    swapped or modified targets are aborted. A folder is recycled whole only
//!    after Mopper has read all of it, found nothing changed since the scan
//!    and no links, hard links or cloud-only files, and found it no bigger
//!    than measured;
//! 8. a leftover's personal data and any cache inside it that has its own
//!    row are left in place: Mopper recycles everything around them;
//! 9. anything Windows won't delete or recycle (in use, permissions,
//!    read-only) is skipped and reported, never retried or forced, and Mopper
//!    never changes permissions or attributes.
//!
//! What this does *not* bind: which version of a file it is. If an app
//! rewrote a named cache file after the scan without it growing, the new
//! version is deleted; it is the same cache file, by name, in the same folder.
//!
//! The receipt reports what actually happened, next to what the scan
//! measured. Each deletion and each recycled item is also logged as it
//! happens, so if cleaning stops partway the window can still say what was
//! done.

use crate::leftovers;
use crate::model::{now_unix, unix_secs, Action, Finding, Group, Scope};
use crate::platform::{
    self, check_chain, is_reparse, is_within, norm, pin, ChainError, Held, KnownDirs, PinError,
};
#[cfg(windows)]
use crate::platform::{final_path, long_path};
use crate::rules::{self, Rule};
use crate::walk::list_dir;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;

/// Files or folders that went one way, with exact totals. Names are kept for
/// the first [`Tally::NAMES`] only, so cleaning a cache of 100,000 files
/// doesn't hold 100,000 names in memory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// Items: a folder recycled whole is one item.
    pub count: u64,
    /// Files, counting those inside folders.
    pub files: u64,
    pub bytes: u64,
    /// Name (relative to the finding's folder) and size, first ones only.
    pub names: Vec<(String, u64)>,
}

impl Tally {
    pub const NAMES: usize = 2000;
    /// One file.
    pub fn add(&mut self, name: String, bytes: u64) {
        self.add_many(name, bytes, 1);
    }
    /// One item holding `files` files (a folder), or one file.
    pub fn add_many(&mut self, name: String, bytes: u64, files: u64) {
        self.count += 1;
        self.files += files;
        self.bytes += bytes;
        if self.names.len() < Self::NAMES {
            self.names.push((name, bytes));
        }
    }
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
    pub fn has(&self, name: &str) -> bool {
        self.names.iter().any(|n| n.0 == name)
    }
}

/// What a cleaner has done so far, logged as it goes, so it is known even if
/// cleaning stops partway.
#[derive(Clone, Debug, Default)]
pub struct Log {
    pub deleted: Tally,
    pub recycled: Tally,
}

#[derive(Clone, Debug, Default)]
pub struct Receipt {
    /// What the scan measured before cleaning.
    pub measured: u64,
    /// Deleted for good.
    pub deleted: Tally,
    /// Moved to the Recycle Bin. Frees no space until the Bin is emptied.
    pub recycled: Tally,
    /// Open in another program (sharing or lock violation). Left in place.
    pub in_use: Tally,
    /// Windows refused access: read-only, protected by permissions, already
    /// being deleted, or still open in a way Windows reports as "access
    /// denied". Mopper can't tell these apart. Left in place.
    pub denied: Tally,
    /// New, bigger or changed since the scan measured it, no longer a plain
    /// file, or beyond the measured total, so not part of what was
    /// confirmed. Left in place.
    pub changed: Tally,
    /// Windows can't put these in the Recycle Bin (too big for it, or the Bin
    /// is turned off for this drive). Left in place: Mopper never deletes
    /// them for good instead.
    pub no_bin: Tally,
    /// Personal data, and caches with a row of their own, left on purpose.
    pub kept: Tally,
    /// Anything else that went wrong, in plain English with optional collapsed technical details.
    pub problems: Vec<crate::errors::UserError>,
    pub free_before: Option<u64>,
    pub free_after: Option<u64>,
    /// The cleaner stopped partway: only what it logged before stopping is
    /// known; nothing else is.
    pub stopped: bool,
}

impl Receipt {
    /// What is known about a finding when the cleaner stopped partway: what
    /// it logged as deleted or recycled, and nothing more.
    pub fn stopped_partway(measured: u64, log: Log) -> Receipt {
        Receipt {
            measured,
            deleted: log.deleted,
            recycled: log.recycled,
            problems: vec![crate::errors::UserError::plain(
                "Cleaning stopped partway. Above is what Mopper logged before it stopped; it can't tell what happened after that. Scan again to see what's left.",
            )],
            stopped: true,
            ..Default::default()
        }
    }

    /// Files and folders left for any reason (in use, refused, changed, no
    /// room in the Bin). Kept data is not counted: that was on purpose.
    pub fn left(&self) -> (u64, u64) {
        [&self.in_use, &self.denied, &self.changed, &self.no_bin]
            .iter()
            .fold((0, 0), |(n, b), t| (n + t.count, b + t.bytes))
    }
    /// Change in the drive's free space, if both readings worked. Other
    /// programs writing at the same time make this differ from what was
    /// deleted; recycling changes it by nothing until the Bin is emptied.
    pub fn free_gained(&self) -> Option<i64> {
        Some(self.free_after? as i64 - self.free_before? as i64)
    }
}

/// Why cleaning did not start. Nothing was cleaned.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    NotCleanable,
    /// Missing, not a folder this rule covers, or changed while being checked.
    FolderChanged(PathBuf),
    /// The folder, or one above it, is a junction or symbolic link.
    Linked(PathBuf),
    /// A program that uses this data is running.
    AppRunning {
        app: String,
        exe: String,
    },
    /// A leftover that an installed app now matches.
    NowInstalled(String),
    /// A leftover that a running program was started from.
    RunningInside(String),
    /// Mopper couldn't list running programs, so it can't tell whether the
    /// app that uses this data is open.
    CantCheckRunning(crate::errors::UserError),
    /// Windows wouldn't let Mopper open the folder to hold it.
    CantOpen(PathBuf, crate::errors::UserError),
}

impl Refused {
    pub fn text(&self) -> String {
        match self {
            Refused::NotCleanable => "This build can't clean this item, so nothing was cleaned.".into(),
            Refused::FolderChanged(p) => format!(
                "{} is no longer the folder Mopper scanned (it is missing, moved, or changed while Mopper was checking it). Nothing was cleaned. Scan again.",
                p.display()
            ),
            Refused::Linked(p) => format!(
                "{} is reached through a link (a junction or symbolic link), so Mopper won't clean anything there: it can't be sure where those files really are. Nothing was cleaned. This can be a deliberate setup, such as AppData moved to another drive.",
                p.display()
            ),
            Refused::AppRunning { app, exe } => format!(
                "{app} is running ({exe}), so Mopper didn't touch its files. Close it — some apps keep running in the background or in the notification area after their windows close — then clean again. Nothing was cleaned."
            ),
            Refused::NowInstalled(app) => format!(
                "Mopper now finds {app} on this PC (installed, or in the Start menu), and this folder matches it, so it may not be a leftover. Nothing was moved."
            ),
            Refused::RunningInside(exe) => format!(
                "{exe} is running from inside this folder, so an app still uses it. Nothing was moved."
            ),
            Refused::CantOpen(_, e) => e.message(),
            Refused::CantCheckRunning(e) => e.message(),
        }
    }

    pub fn technical(&self) -> Option<&str> {
        match self {
            Refused::CantOpen(_, e) | Refused::CantCheckRunning(e) => e.technical(),
            _ => None,
        }
    }
}

/// Clean one finding. `drive_root` is only used to read free space.
#[cfg(test)]
pub fn clean(f: &Finding, dirs: &KnownDirs, drive_root: &Path) -> Result<Receipt, Refused> {
    clean_logged(
        f,
        dirs,
        drive_root,
        &Mutex::new(Log::default()),
        &AtomicBool::new(false),
    )
}

/// Tests only: a callback run at named moments during cleaning.
#[cfg(test)]
type Hook = Box<dyn FnMut(&str, &Path, &str)>;

/// Tests only: stop (panic) right after this many deletions or recycled
/// items in this folder. Shared by all threads, so a test can stop the
/// window's own cleaner thread; keyed by folder, so tests running at the
/// same time don't meet.
#[cfg(test)]
pub(crate) static FAIL_AFTER: Mutex<Vec<(PathBuf, u64)>> = Mutex::new(Vec::new());

#[cfg(test)]
fn fail_after(dir: &Path) -> Option<u64> {
    FAIL_AFTER
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|(d, _)| d == dir)
        .map(|x| x.1)
}

#[cfg(test)]
thread_local! {
    /// Tests only: the folder listing fails at this entry (0 = the first).
    static FAIL_LISTING_AT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    /// Tests only: reading this file's details fails.
    static FAIL_DETAILS_OF: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// Tests only: treat a file with this name as cloud-only (OneDrive).
    static CLOUD_OF: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// Tests only: listing the running programs fails.
    static FAIL_PROCESS_LIST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Tests only: no program is running, whatever this PC runs. For a test of
    /// what a clean deletes, not of the running-program check.
    static NO_PROCESSES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Tests only: called at "before pin" (folder, ""), "listed" and "opened"
    /// (folder, file name) and "before recycle" (parent folder, name), so a
    /// test can change things at that moment.
    static HOOK: std::cell::RefCell<Option<Hook>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn hook(stage: &str, dir: &Path, name: &str) {
    HOOK.with(|h| {
        if let Some(f) = h.borrow_mut().as_mut() {
            f(stage, dir, name);
        }
    });
}

#[cfg(not(test))]
#[inline(always)]
fn hook(_: &str, _: &Path, _: &str) {}

#[cfg(test)]
fn is_test_cloud(e: &crate::walk::Entry<'_>) -> bool {
    e.with_name(|name| CLOUD_OF.with(|c| c.borrow().as_deref() == Some(name)))
}

#[cfg(not(test))]
#[inline(always)]
fn is_test_cloud(_: &crate::walk::Entry<'_>) -> bool {
    false
}

fn running_processes() -> std::io::Result<Vec<platform::Proc>> {
    #[cfg(test)]
    if FAIL_PROCESS_LIST.with(std::cell::Cell::get) {
        return Err(std::io::Error::other("injected for a test"));
    }
    #[cfg(test)]
    if NO_PROCESSES.with(std::cell::Cell::get) {
        return Ok(Vec::new());
    }
    platform::running_processes()
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct LookupCounts {
    chromium_caches: usize,
    leftover_candidates: usize,
    installed_apps: usize,
    shortcuts: usize,
    running_processes: usize,
}

/// Reuse lookups within a finding only. Another process can start or
/// an application can be installed between two findings in one batch.
#[derive(Default)]
pub struct CleanBatch {
    chromium_caches: Option<Vec<rules::ChromiumCache>>,
    leftover_candidates: Option<Vec<leftovers::Candidate>>,
    installed_apps: Option<Vec<platform::InstalledApp>>,
    running_procs: Option<Result<Vec<platform::Proc>, String>>,
    #[cfg(test)]
    counts: LookupCounts,
}

impl CleanBatch {
    pub fn new() -> Self {
        Self::default()
    }

    fn chromium_caches(&mut self, dirs: &KnownDirs) -> &[rules::ChromiumCache] {
        self.chromium_caches.get_or_insert_with(|| {
            #[cfg(test)]
            {
                self.counts.chromium_caches += 1;
            }
            rules::find_chromium_caches(dirs)
        })
    }

    fn leftover_candidates(&mut self, dirs: &KnownDirs) -> &[leftovers::Candidate] {
        self.leftover_candidates.get_or_insert_with(|| {
            #[cfg(test)]
            {
                self.counts.leftover_candidates += 1;
            }
            leftovers::candidates(dirs)
        })
    }

    fn installed_apps(&mut self, dirs: &KnownDirs) -> &[platform::InstalledApp] {
        self.installed_apps.get_or_insert_with(|| {
            #[cfg(test)]
            {
                self.counts.installed_apps += 1;
                self.counts.shortcuts += 1;
            }
            leftovers::known_apps(dirs)
        })
    }

    fn running_procs(&mut self) -> Result<&[platform::Proc], &str> {
        let res = self.running_procs.get_or_insert_with(|| {
            #[cfg(test)]
            {
                self.counts.running_processes += 1;
            }
            running_processes().map_err(|e| e.to_string())
        });
        res.as_deref().map_err(String::as_str)
    }

    /// Clean one finding within this batch, logging each deleted file and
    /// recycled item the moment it is gone, so a caller can still report it
    /// if cleaning stops partway. Checks `cancel` cooperatively between items
    /// without interrupting an in-flight file deletion handle or shell recycle call.
    pub fn clean_logged(
        &mut self,
        f: &Finding,
        dirs: &KnownDirs,
        drive_root: &Path,
        log: &Mutex<Log>,
        cancel: &AtomicBool,
    ) -> Result<Receipt, Refused> {
        if cancel.load(Relaxed) {
            let free = platform::free_space(drive_root);
            let done = log.lock().unwrap_or_else(|p| p.into_inner()).clone();
            let mut r = Receipt::stopped_partway(f.bytes, done);
            r.free_before = free;
            r.free_after = free;
            r.problems = vec![USER_STOPPED.into()];
            return Ok(r);
        }
        self.chromium_caches = None;
        self.leftover_candidates = None;
        self.installed_apps = None;
        self.running_procs = None;
        // (1) and (2): the rule, and the finding as that rule measured it.
        let rule = authorise(f, dirs, self)?;
        for p in &f.paths {
            chain(p)?;
        }
        // (3) Nothing that uses it is running.
        let busy = not_running(f, rule, self)?;
        // (4) Held open until we're done. A folder recycled whole can't be held
        // itself (that would stop it moving), so its parent is held instead.
        let whole = recycles_whole(f);
        let mut pins = Vec::new();
        for p in &f.paths {
            let held = if whole {
                p.parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| p.clone())
            } else {
                p.clone()
            };
            hook("before pin", p, "");
            match pin(&held) {
                Ok(h) => pins.push(h),
                Err(PinError::Open(e)) if e.kind() != std::io::ErrorKind::NotFound => {
                    let err = crate::errors::classify_io_error(
                        &e,
                        crate::errors::IoContext::OpenFolder {
                            target: held.display().to_string(),
                        },
                    );
                    return Err(Refused::CantOpen(held, err));
                }
                Err(_) => return Err(Refused::FolderChanged(p.clone())),
            }
            // Checked again now that it is held: nothing can change it from here.
            chain(p)?;
        }

        let mut run = Run {
            f,
            r: Receipt {
                measured: f.bytes,
                free_before: platform::free_space(drive_root),
                ..Default::default()
            },
            budget: f.reclaimable(),
            cutoff: if f.measured_at != 0 {
                anchored_cutoff(f.scope, f.measured_at, now_unix())
            } else {
                f.scope.cutoff()
            },
            log,
            cancel,
            #[cfg(test)]
            at: PathBuf::new(),
            busy,
            recycler: None,
        };
        match f.action {
            Action::DeleteNow if !f.scope.only_files.is_empty() => {
                for dir in &f.paths {
                    if run.cancelled() {
                        break;
                    }
                    run.set_at(dir);
                    run.delete_named(dir);
                }
            }
            Action::DeleteNow => {
                for dir in &f.paths {
                    if run.cancelled() {
                        break;
                    }
                    run.set_at(dir);
                    run.delete_tree(dir, "", 0);
                }
            }
            Action::Recycle => run.recycle(),
        }
        drop(pins);
        let mut r = run.r;
        for t in [&mut r.in_use, &mut r.denied, &mut r.changed, &mut r.no_bin] {
            t.names.sort_by_key(|a| std::cmp::Reverse(a.1));
        }
        r.free_after = platform::free_space(drive_root);
        if cancel.load(Relaxed) {
            r.stopped = true;
            r.problems.insert(0, USER_STOPPED.into());
        }
        Ok(r)
    }
}

/// Clean one finding, logging each deleted file and recycled item the moment
/// it is gone, so a caller can still report it if cleaning stops partway.
#[allow(dead_code)]
pub fn clean_logged(
    f: &Finding,
    dirs: &KnownDirs,
    drive_root: &Path,
    log: &Mutex<Log>,
    cancel: &AtomicBool,
) -> Result<Receipt, Refused> {
    CleanBatch::new().clean_logged(f, dirs, drive_root, log, cancel)
}

const USER_STOPPED: &str = "Stopped at your request. Above is what Mopper logged before it stopped; untouched items were left in place. Scan again to see what's left.";

/// The rule that lets Mopper clean this finding, after checking that the
/// finding is still what that rule measured on this PC.
fn authorise(
    f: &Finding,
    dirs: &KnownDirs,
    batch: &mut CleanBatch,
) -> Result<&'static Rule, Refused> {
    let rule = f
        .rule
        .and_then(rules::by_id)
        .filter(|r| r.may_clean())
        .ok_or(Refused::NotCleanable)?;
    if f.action != rule.action()
        || f.scope.only_files != rule.only_files
        || f.scope.min_age_days != rule.min_age_days
        || f.paths.is_empty()
    {
        return Err(Refused::NotCleanable);
    }
    let allowed: Vec<String> = match rule.id {
        "chromium" | "chromium-layout" => {
            let known = rule.id == "chromium";
            batch
                .chromium_caches(dirs)
                .iter()
                .filter(|c| c.app == f.app && c.known == known)
                .flat_map(|c| &c.dirs)
                .map(|p| norm(p))
                .collect()
        }
        "leftover" => {
            if f.group != Group::Leftovers || f.paths.len() != 1 {
                return Err(Refused::NotCleanable);
            }
            let here = norm(&f.paths[0]);
            let Some((cand_path, cand_name)) = batch
                .leftover_candidates(dirs)
                .iter()
                .find(|c| norm(&c.path) == here && leftovers::squash(&c.name).len() >= 3)
                .map(|c| (c.path.clone(), c.name.clone()))
            else {
                return Err(Refused::FolderChanged(f.paths[0].clone()));
            };
            // Installed since the scan? Then it isn't a leftover.
            let apps = batch.installed_apps(dirs);
            if let Some(a) = leftovers::owner_with_dirs(&cand_path, &cand_name, apps, dirs) {
                return Err(Refused::NowInstalled(a.name.clone()));
            }
            vec![here]
        }
        _ => rule
            .patterns
            .iter()
            .flat_map(|p| rules::expand(p, dirs))
            .map(|p| norm(&p))
            .collect(),
    };
    for p in &f.paths {
        if !allowed.contains(&norm(p)) {
            return Err(Refused::FolderChanged(p.clone()));
        }
    }
    Ok(rule)
}

/// (3) Refuses while a program that uses the data runs. Returns the
/// folders inside the finding that some other running program was started
/// from (an installer running from the temporary folder, say): cleaning
/// leaves those alone.
fn not_running(f: &Finding, rule: &Rule, batch: &mut CleanBatch) -> Result<Vec<PathBuf>, Refused> {
    let mut exes: Vec<&str> = rule.close_first.to_vec();
    if rule.id == "chromium" {
        exes.extend(rules::chromium_exes(&f.app));
    }
    let leftover = rule.id == "leftover";
    // Only a rule that waits for an app to close, or that recycles (where a
    // folder a program was started from is left), needs the list. The
    // thumbnail cache needs neither: a file Explorer holds is left as in use.
    if exes.is_empty() && f.action != Action::Recycle {
        return Ok(Vec::new());
    }
    let procs = batch.running_procs().map_err(|e| {
        Refused::CantCheckRunning(crate::errors::classify_message(
            e,
            crate::errors::IoContext::ListRunningApps,
        ))
    })?;
    let mut busy = Vec::new();
    for p in procs {
        if exes.iter().any(|e| p.name.eq_ignore_ascii_case(e)) {
            let app = if rule.id == "chromium" {
                f.app.clone()
            } else {
                rule.app.to_string()
            };
            return Err(Refused::AppRunning {
                app,
                exe: p.name.clone(),
            });
        }
        let Some(dir) = p.path.as_deref().and_then(Path::parent) else {
            continue;
        };
        if f.paths.iter().any(|root| is_within(dir, root)) {
            if leftover {
                return Err(Refused::RunningInside(p.name.clone()));
            }
            busy.push(dir.to_path_buf());
        }
    }
    Ok(busy)
}

/// A leftover with nothing inside to keep is recycled as one folder.
fn recycles_whole(f: &Finding) -> bool {
    f.rule == Some("leftover") && f.personal.is_empty() && f.exclude.is_empty()
}

/// Age cutoff for `scope` anchored to `measured_at` when present, never looser
/// than `now`, and never `0` when `scope.min_age_days > 0` (since
/// `rules::covers` treats `0` as "no age limit").
fn anchored_cutoff(scope: Scope, measured_at: u64, now: u64) -> u64 {
    if scope.min_age_days == 0 {
        0
    } else {
        let anchor = if measured_at != 0 {
            measured_at.min(now)
        } else {
            now
        };
        scope.cutoff_at(anchor).max(1)
    }
}

/// One finding being cleaned.
struct Run<'a> {
    f: &'a Finding,
    r: Receipt,
    /// Bytes still allowed: what the button showed, less what's been cleaned.
    budget: u64,
    /// The rule's age limit as a Unix time (0 = none).
    cutoff: u64,
    log: &'a Mutex<Log>,
    cancel: &'a AtomicBool,
    /// The folder being cleaned, for the test-only stop.
    #[cfg(test)]
    at: PathBuf,
    /// Folders inside the finding that a running program was started from.
    /// Nothing in them is recycled.
    busy: Vec<PathBuf>,
    /// The shell's Recycle Bin, started on first use.
    recycler: Option<Result<platform::Recycler, crate::errors::UserError>>,
}

impl Run<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.load(Relaxed)
    }

    fn deleted(&mut self, name: String, n: u64, files: u64) {
        self.log
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .deleted
            .add_many(name.clone(), n, files);
        self.r.deleted.add_many(name, n, files);
        self.budget = self.budget.saturating_sub(n);
        self.maybe_stop();
    }

    fn recycled(&mut self, name: String, n: u64, files: u64) {
        self.log
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .recycled
            .add_many(name.clone(), n, files);
        self.r.recycled.add_many(name, n, files);
        self.budget = self.budget.saturating_sub(n);
        self.maybe_stop();
    }

    #[cfg(test)]
    fn set_at(&mut self, dir: &Path) {
        self.at = dir.to_path_buf();
    }
    #[cfg(not(test))]
    #[inline(always)]
    fn set_at(&mut self, _dir: &Path) {}

    #[cfg(test)]
    fn maybe_stop(&self) {
        let done = self.r.deleted.count + self.r.recycled.count;
        if fail_after(&self.at) == Some(done) {
            panic!("test: cleaner stopped after {done} item(s)");
        }
    }
    #[cfg(not(test))]
    #[inline(always)]
    fn maybe_stop(&self) {}

    /// Sorts a refusal from Windows into the receipt.
    fn failed(&mut self, name: String, n: u64, files: u64, err: std::io::Error) {
        if in_use(&err) {
            self.r.in_use.add_many(name, n, files);
        } else if denied(&err) {
            self.r.denied.add_many(name, n, files);
        } else {
            self.r.problems.push(crate::errors::classify_io_error(
                &err,
                crate::errors::IoContext::CleanItem { name },
            ));
        }
    }

    /// Named files directly in `dir` (the thumbnail cache): only names the
    /// scan measured, each no bigger than then.
    fn delete_named(&mut self, dir: &Path) {
        if self.cancelled() {
            return;
        }
        let f = self.f;
        let entries = match fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) => {
                self.r.problems.push(crate::errors::classify_io_error(
                    &e,
                    crate::errors::IoContext::OpenFolder {
                        target: dir.display().to_string(),
                    },
                ));
                return;
            }
        };
        #[cfg(test)]
        let mut listing_index = 0usize;
        #[cfg_attr(test, allow(clippy::explicit_counter_loop))]
        for e in entries {
            if self.cancelled() {
                return;
            }
            #[cfg(test)]
            let e = {
                let i = listing_index;
                listing_index += 1;
                if FAIL_LISTING_AT.with(|c| c.get()) == Some(i) {
                    Err(std::io::Error::other("test: listing failed"))
                } else {
                    e
                }
            };
            let e = match e {
                Ok(e) => e,
                Err(err) => {
                    // The listing stopped early: say so rather than imply
                    // every matching file was seen.
                    self.r.problems.push(crate::errors::classify_io_error(
                        &err,
                        crate::errors::IoContext::ListFolder {
                            target: dir.display().to_string(),
                        },
                    ));
                    break;
                }
            };
            let name = e.file_name().to_string_lossy().into_owned();
            // Not followed: a link reports itself, never its target.
            let meta = e.metadata();
            #[cfg(test)]
            let meta = if FAIL_DETAILS_OF.with(|c| c.borrow().as_deref() == Some(name.as_str())) {
                Err(std::io::Error::other("test: details unreadable"))
            } else {
                meta
            };
            let meta = match meta {
                Ok(m) => m,
                Err(err) => {
                    if rules::covers(f.scope.only_files, 0, &name, 0, 0) {
                        self.r.problems.push(crate::errors::classify_io_error(
                            &err,
                            crate::errors::IoContext::ReadFileDetails { name },
                        ));
                    }
                    continue;
                }
            };
            if !meta.file_type().is_file() || is_reparse(&meta) {
                continue;
            }
            let (mtime, ctime) = (unix_secs(meta.modified()), unix_secs(meta.created()));
            if !rules::covers(f.scope.only_files, self.cutoff, &name, mtime, ctime) {
                continue;
            }
            let max = match f.seen.iter().find(|s| s.0 == name) {
                Some(s) if meta.len() <= s.1 => s.1,
                _ => {
                    self.r.changed.add(name, meta.len());
                    continue;
                }
            };
            hook("listed", dir, &name);
            if self.cancelled() {
                return;
            }
            // Checked and deleted through one handle. Named cache files are
            // rewritten all the time, so "changed since the scan" is judged
            // by name and size here, not by time.
            let limits = Limits {
                max,
                cutoff: self.cutoff,
                before: u64::MAX,
            };
            self.remove(dir, &name, name.clone(), meta.len(), limits);
        }
    }

    /// Deletes one file through a checked handle and records what happened.
    fn remove(&mut self, dir: &Path, name: &str, shown: String, listed: u64, limits: Limits) {
        match remove_checked(dir, name, limits) {
            Removal::Deleted(n) => self.deleted(shown, n, 1),
            Removal::Changed(n) => self.r.changed.add(shown, n),
            Removal::Linked => self.r.problems.push(crate::errors::UserError::plain(format!(
                "{shown} was left: it also has another name elsewhere on the drive (a hard link), so deleting it here wouldn't free space."
            ))),
            // Something else removed it first: nothing was left, and Mopper
            // didn't delete it. "Not found" alone isn't enough, so look.
            Removal::Failed(err)
                if err.kind() == std::io::ErrorKind::NotFound
                    && fs::symlink_metadata(dir.join(name)).is_err() => {}
            // (9) Never retried or forced.
            Removal::Failed(err) => self.failed(shown, listed, 1, err),
        }
    }

    /// Every plain file in `dir` and below that the scope covers, created and
    /// last changed before the scan measured it, up to the measured total.
    fn delete_tree(&mut self, dir: &Path, rel: &str, depth: u32) {
        if self.cancelled() {
            return;
        }
        let Some(listing) = self.open_folder(dir, rel, depth) else {
            return;
        };
        let (files, subdirs, _pin) = listing;
        for (name, size, mtime, ctime) in files {
            if self.cancelled() {
                return;
            }
            let shown = join(rel, &name);
            if !rules::covers(&[], self.cutoff, &name, mtime, ctime) {
                continue; // too new for the age limit: the scan didn't count it either
            }
            if !self.unchanged(mtime, ctime) || size > self.budget {
                self.r.changed.add(shown, size);
                continue;
            }
            hook("listed", dir, &name);
            if self.cancelled() {
                return;
            }
            let limits = Limits {
                max: self.budget,
                cutoff: self.cutoff,
                before: self.f.measured_at,
            };
            self.remove(dir, &name, shown, size, limits);
        }
        for s in subdirs {
            if self.cancelled() {
                return;
            }
            self.delete_tree(&dir.join(&s), &join(rel, &s), depth + 1);
        }
    }

    /// Created and last changed before the scan measured the finding.
    fn unchanged(&self, mtime: u64, ctime: u64) -> bool {
        mtime != 0 && mtime < self.f.measured_at && (ctime == 0 || ctime < self.f.measured_at)
    }

    /// Holds `dir` open (its parents can't move while it is held) and lists
    /// it: plain files with size and times, and real subfolders. Links,
    /// cloud-only files and anything unreadable are left.
    #[allow(clippy::type_complexity)]
    fn open_folder(
        &mut self,
        dir: &Path,
        rel: &str,
        depth: u32,
    ) -> Option<(Vec<(String, u64, u64, u64)>, Vec<String>, Option<Held>)> {
        let shown = if rel.is_empty() {
            dir.display().to_string()
        } else {
            rel.to_string()
        };
        if depth > 64 {
            self.r
                .problems
                .push(crate::errors::UserError::plain(format!(
                    "{shown} is nested too deeply, so Mopper left it."
                )));
            return None;
        }
        let pin = if depth == 0 {
            None // the folder itself was held before cleaning began
        } else {
            hook("before pin", dir, "");
            match pin(dir) {
                Ok(p) => Some(p),
                Err(PinError::Open(e)) if e.kind() != std::io::ErrorKind::NotFound => {
                    self.r.problems.push(crate::errors::classify_io_error(
                        &e,
                        crate::errors::IoContext::OpenFolder { target: shown },
                    ));
                    return None;
                }
                Err(_) => {
                    self.r
                        .problems
                        .push(crate::errors::UserError::plain(format!(
                            "{shown} changed while Mopper was cleaning, so it was left."
                        )));
                    return None;
                }
            }
        };
        let (mut files, mut subdirs) = (Vec::new(), Vec::new());
        let mut cloud = 0u64;
        let listed = list_dir(dir, &mut |e| {
            if e.is_link {
                return; // links are never followed or deleted
            }
            if e.is_dir {
                subdirs.push(e.name_to_string());
            } else if e.cloud || is_test_cloud(&e) {
                cloud += e.size;
            } else {
                files.push((e.name_to_string(), e.size, e.mtime, e.ctime));
            }
        });
        if let Err(err) = listed {
            self.r.problems.push(crate::errors::classify_io_error(
                &err,
                crate::errors::IoContext::ListFolder {
                    target: shown.clone(),
                },
            ));
        }
        if cloud > 0 {
            self.r
                .problems
                .push(crate::errors::UserError::plain(format!(
                    "{shown} holds files that are only in the cloud (OneDrive); Mopper left them."
                )));
        }
        Some((files, subdirs, pin))
    }

    // ------------------------------------------------------------ recycle --

    fn recycle(&mut self) {
        if self.cancelled() {
            return;
        }
        // Start COM / the shell Recycler before validating the first item so
        // initialization doesn't sit inside the check-to-use gap.
        if self.recycler.is_none() {
            self.recycler = Some(platform::Recycler::new().map_err(|e| {
                crate::errors::classify_io_error(&e, crate::errors::IoContext::StartRecycleBin)
            }));
        }
        let f = self.f;
        if f.rule == Some("leftover") {
            let root = f.paths[0].clone();
            self.set_at(&root);
            if recycles_whole(f) {
                let name = root
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.recycle_unit(&root, name, true, 0, None);
            } else {
                let keep: Vec<PathBuf> = f
                    .personal
                    .iter()
                    .map(|p| p.path.clone())
                    .chain(f.exclude.iter().cloned())
                    .collect();
                self.recycle_around(&root, "", &keep, 0);
            }
        } else if f.scope.min_age_days > 0 {
            // Old files only: one by one, folders stay.
            for dir in &f.paths {
                if self.cancelled() {
                    return;
                }
                self.set_at(dir);
                let Some(summaries) = measure_tree(dir, &self.busy, self.cancel) else {
                    return;
                };
                self.recycle_tree(dir, "", 0, &summaries);
            }
        } else {
            // Everything inside each folder; the folder itself stays.
            for dir in &f.paths {
                if self.cancelled() {
                    return;
                }
                self.set_at(dir);
                self.recycle_around(dir, "", &f.exclude, 0);
            }
        }
    }

    /// Recycles everything in `dir` except `keep` (and the folders on the way
    /// to it), which stays where it is.
    fn recycle_around(&mut self, dir: &Path, rel: &str, keep: &[PathBuf], depth: u32) {
        if self.cancelled() || self.is_busy(dir, rel) {
            return;
        }
        let Some((files, subdirs, _pin)) = self.open_folder(dir, rel, depth) else {
            return;
        };
        for (name, ..) in files {
            if self.cancelled() {
                return;
            }
            let p = dir.join(&name);
            if keep.iter().any(|k| is_within(&p, k)) {
                continue;
            }
            self.recycle_unit(&p, join(rel, &name), false, depth + 1, None);
        }
        for s in subdirs {
            if self.cancelled() {
                return;
            }
            let p = dir.join(&s);
            let shown = join(rel, &s);
            if let Some(k) = keep.iter().find(|k| is_within(&p, k)) {
                // Personal data is listed as kept; a cache with its own row
                // is simply left to that row.
                if let Some(pd) = self.f.personal.iter().find(|x| norm(&x.path) == norm(k)) {
                    self.r.kept.add_many(shown, pd.bytes, 0);
                }
            } else if keep.iter().any(|k| is_within(k, &p))
                || self.busy.iter().any(|b| is_within(b, &p))
            {
                self.recycle_around(&p, &shown, keep, depth + 1);
            } else {
                self.recycle_unit(&p, shown, true, depth + 1, None);
            }
        }
    }

    /// Old enough files in `dir` and below. A folder whose files are all old
    /// enough goes as one item; otherwise Mopper looks inside it.
    fn recycle_tree(
        &mut self,
        dir: &Path,
        rel: &str,
        depth: u32,
        summaries: &HashMap<PathBuf, Measured>,
    ) {
        if self.cancelled() || self.is_busy(dir, rel) {
            return;
        }
        let Some((files, subdirs, _pin)) = self.open_folder(dir, rel, depth) else {
            return;
        };
        for (name, ..) in files {
            if self.cancelled() {
                return;
            }
            self.recycle_unit(&dir.join(&name), join(rel, &name), false, depth + 1, None);
        }
        for s in subdirs {
            if self.cancelled() {
                return;
            }
            let p = dir.join(&s);
            let shown = join(rel, &s);
            let whole = if self.busy.iter().any(|b| is_within(b, &p)) {
                None
            } else {
                summaries.get(&p).copied().filter(|m| {
                    m.files > 0
                        && m.unreadable == 0
                        && !m.cloud
                        && m.links == 0
                        && m.hard_links == 0
                        && m.newest_m != 0
                        && rules::covers(&[], self.cutoff, "", m.newest_m, m.newest_c)
                })
            };
            if self.cancelled() {
                return;
            }
            if let Some(m) = whole {
                self.recycle_unit(&p, shown, true, depth + 1, Some(m));
            } else {
                self.recycle_tree(&p, &shown, depth + 1, summaries);
            }
        }
    }

    /// A running program was started from this folder: nothing in it is
    /// recycled.
    fn is_busy(&mut self, dir: &Path, rel: &str) -> bool {
        if !self.busy.iter().any(|b| norm(b) == norm(dir)) {
            return false;
        }
        let shown = if rel.is_empty() {
            dir.display().to_string()
        } else {
            rel.to_string()
        };
        self.r
            .problems
            .push(crate::errors::UserError::plain(format!(
                "{shown} was left: a program running now was started from there."
            )));
        true
    }

    /// Checks one file or folder against what the scan measured, then asks
    /// Windows to move it to the Recycle Bin. `depth` is the item's own
    /// depth below the finding's folder.
    fn recycle_unit(
        &mut self,
        path: &Path,
        shown: String,
        is_dir: bool,
        depth: u32,
        measured: Option<Measured>,
    ) {
        if self.cancelled() {
            return;
        }
        let (bytes, files) = if is_dir {
            let m = match measured {
                Some(m) => m,
                None => {
                    let Some(m) = measure(path, Some(self.cancel)) else {
                        return;
                    };
                    m
                }
            };
            // An empty folder has no times to check; it holds nothing new.
            let changed =
                (m.files > 0 && !self.unchanged(m.newest_m, m.newest_c)) || m.bytes > self.budget;
            if m.links > 0 || m.hard_links > 0 || m.unreadable > 0 || m.cloud || changed {
                // Not as one item: Mopper goes inside and checks each item on
                // its own (decision 25), leaving links, unreadable items,
                // cloud-only files, and anything changed or over budget.
                let rel = if depth == 0 { "" } else { shown.as_str() };
                if self.cutoff > 0 {
                    let Some(summaries) = measure_tree(path, &self.busy, self.cancel) else {
                        return;
                    };
                    self.recycle_tree(path, rel, depth.max(1), &summaries);
                } else {
                    self.recycle_around(path, rel, &[], depth.max(1));
                }
                return;
            }
            (m.bytes, m.files)
        } else {
            let d = match inspect_file_no_follow(path) {
                Ok(d) => d,
                Err(e) => {
                    self.r.problems.push(crate::errors::classify_io_error(
                        &e,
                        crate::errors::IoContext::ReadFileDetails { name: shown },
                    ));
                    return;
                }
            };
            if d.is_dir || d.is_reparse || d.is_cloud {
                self.r.changed.add(shown, d.size);
                return;
            }
            if d.links > 1 {
                self.r.problems.push(crate::errors::UserError::plain(format!(
                    "{shown} was left: it also has another name elsewhere on the drive (a hard link), so recycling it here wouldn't free space."
                )));
                return;
            }
            if !rules::covers(&[], self.cutoff, &shown, d.mtime, d.ctime) {
                return; // too new for the age limit: the scan didn't count it either
            }
            if !self.unchanged(d.mtime, d.ctime) || d.size > self.budget {
                self.r.changed.add(shown, d.size);
                return;
            }
            (d.size, 1)
        };
        let parent = path.parent().unwrap_or(path).to_path_buf();
        hook("before recycle", &parent, &shown);
        if self.cancelled() {
            return;
        }
        // Each item must still match the size charged to its receipt. The rest
        // of the confirmed budget belongs to subsequent items.
        let limits = Limits {
            max: bytes,
            cutoff: self.cutoff,
            before: self.f.measured_at,
        };
        let expected_long = long_path_or_self(path);
        let expected_norm = norm(&expected_long);
        let check_name = shown.clone();
        let validator = move |item_path: &Path| -> platform::RecycleCheck {
            validate_recycle_item(
                item_path,
                &expected_long,
                &expected_norm,
                &check_name,
                is_dir,
                files,
                limits,
            )
        };
        let recycler = self.recycler.get_or_insert_with(|| {
            platform::Recycler::new().map_err(|e| {
                crate::errors::classify_io_error(&e, crate::errors::IoContext::StartRecycleBin)
            })
        });
        let outcome = match recycler {
            Ok(r) => r.recycle(path, validator),
            Err(err) => {
                // One note for the whole run, not the same nameless line
                // once per item.
                if !self.r.problems.contains(err) {
                    self.r.problems.push(err.clone());
                }
                return;
            }
        };
        // What Windows reported is checked against the disk: an item is
        // only called "left" if it's still there, and only "recycled" if
        // it's gone.
        let still_there = fs::symlink_metadata(path).is_ok();
        match outcome {
            platform::Recycled::Done if !still_there => self.recycled(shown, bytes, files),
            platform::Recycled::Done => {
                self.r.problems.push(crate::errors::UserError::plain(format!(
                    "Windows reported {shown} as recycled, but it's still there."
                )));
            }
            platform::Recycled::DeletedForGood => {
                self.r.problems.push(crate::errors::UserError::plain(format!(
                    "Windows deleted {shown} for good instead of putting it in the Recycle Bin."
                )));
                self.deleted(shown, bytes, files);
            }
            // A file something else removed first. Not for a folder: "not
            // found" can be about one file inside it, so what became of the
            // rest is unknown and is said below.
            platform::Recycled::Failed(ref err)
                if !still_there && !is_dir && err.kind() == std::io::ErrorKind::NotFound => {}
            _ if !still_there => {
                self.r.problems.push(crate::errors::UserError::plain(format!(
                    "Windows reported a problem with {shown}, but it's gone; Mopper can't tell whether it's in the Recycle Bin, so it's counted as deleted."
                )));
                self.deleted(shown, bytes, files);
            }
            platform::Recycled::NoBin => self.r.no_bin.add_many(shown, bytes, files),
            platform::Recycled::Changed(n) => self.r.changed.add_many(shown, n, if is_dir { files } else { 1 }),
            platform::Recycled::Linked => self.r.problems.push(crate::errors::UserError::plain(format!(
                "{shown} was left: it also has another name elsewhere on the drive (a hard link), so recycling it here wouldn't free space."
            ))),
            platform::Recycled::Cloud if is_dir => self.r.problems.push(crate::errors::UserError::plain(format!(
                "{shown} was left: it holds files that are only in the cloud (OneDrive). Recycling them would delete them from OneDrive too."
            ))),
            platform::Recycled::Cloud => self.r.changed.add(shown, bytes),
            platform::Recycled::Failed(err) => self.failed(shown, bytes, files, err),
        }
    }
}

/// `rel\name`, or `name` at the top.
fn join(rel: &str, name: &str) -> String {
    if rel.is_empty() {
        name.to_string()
    } else {
        format!("{rel}{}{name}", std::path::MAIN_SEPARATOR)
    }
}

/// A folder about to be recycled whole, read in full.
#[derive(Clone, Copy, Default)]
struct Measured {
    bytes: u64,
    files: u64,
    newest_m: u64,
    newest_c: u64,
    cloud: bool,
    unreadable: u32,
    /// Junctions and symbolic links inside.
    links: u32,
    /// Files with more than one name (hard links) inside.
    hard_links: u32,
}

/// Reads all of `dir`, without following links (a link inside moves with
/// the folder as a link; what it points to is not touched). Returns `None`
/// if `cancel` is triggered before the walk completes.
fn measure(dir: &Path, cancel: Option<&AtomicBool>) -> Option<Measured> {
    let cancelled = || cancel.is_some_and(|c| c.load(Relaxed));
    let mut m = Measured::default();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if cancelled() {
            return None;
        }
        let listed = list_dir(&d, &mut |e| {
            if cancelled() {
                return;
            }
            if e.is_link {
                m.links += 1;
                return;
            }
            if e.is_dir {
                stack.push(e.join_to(&d));
                return;
            }
            m.cloud |= e.cloud || is_test_cloud(&e);
            if !e.cloud {
                match hard_link_count(&e.join_to(&d)) {
                    Ok(n) if n > 1 => m.hard_links += 1,
                    Ok(_) => {}
                    Err(_) => m.unreadable += 1,
                }
            }
            m.files += 1;
            m.bytes += e.size;
            m.newest_m = m.newest_m.max(e.mtime);
            m.newest_c = m.newest_c.max(e.ctime);
        });
        if cancelled() {
            return None;
        }
        if listed.is_err() {
            m.unreadable += 1;
        }
    }
    Some(m)
}

/// Measures every non-busy folder under `root` in one iterative bottom-up pass
/// without following links, folding child totals into each parent directory.
/// Returns `None` if `cancel` is triggered before the walk completes.
fn measure_tree(
    root: &Path,
    busy: &[PathBuf],
    cancel: &AtomicBool,
) -> Option<HashMap<PathBuf, Measured>> {
    if cancel.load(Relaxed) {
        return None;
    }
    let busy_norm: Vec<String> = busy.iter().map(|b| norm(b)).collect();
    let is_busy = |p: &Path| !busy_norm.is_empty() && busy_norm.iter().any(|b| *b == norm(p));
    if is_busy(root) {
        return Some(HashMap::new());
    }
    let mut nodes: Vec<(PathBuf, Option<usize>, Measured)> = Vec::new();
    let mut stack: Vec<(PathBuf, Option<usize>)> = vec![(root.to_path_buf(), None)];
    while let Some((d, parent)) = stack.pop() {
        if cancel.load(Relaxed) {
            return None;
        }
        let idx = nodes.len();
        let mut m = Measured::default();
        let listed = list_dir(&d, &mut |e| {
            if cancel.load(Relaxed) {
                return;
            }
            if e.is_link {
                m.links += 1;
                return;
            }
            if e.is_dir {
                let child = e.join_to(&d);
                if !is_busy(&child) {
                    stack.push((child, Some(idx)));
                }
                return;
            }
            m.cloud |= e.cloud || is_test_cloud(&e);
            if !e.cloud {
                match hard_link_count(&e.join_to(&d)) {
                    Ok(n) if n > 1 => m.hard_links += 1,
                    Ok(_) => {}
                    Err(_) => m.unreadable += 1,
                }
            }
            m.files += 1;
            m.bytes += e.size;
            m.newest_m = m.newest_m.max(e.mtime);
            m.newest_c = m.newest_c.max(e.ctime);
        });
        if cancel.load(Relaxed) {
            return None;
        }
        if listed.is_err() {
            m.unreadable += 1;
        }
        nodes.push((d, parent, m));
    }
    for i in (0..nodes.len()).rev() {
        if let Some(p) = nodes[i].1 {
            let child = nodes[i].2;
            let par = &mut nodes[p].2;
            par.bytes += child.bytes;
            par.files += child.files;
            par.newest_m = par.newest_m.max(child.newest_m);
            par.newest_c = par.newest_c.max(child.newest_c);
            par.cloud |= child.cloud;
            par.unreadable += child.unreadable;
            par.links += child.links;
            par.hard_links += child.hard_links;
        }
    }
    Some(nodes.into_iter().map(|(path, _, m)| (path, m)).collect())
}

/// Metadata read without following links, with the handle closed immediately.
struct FileDetails {
    is_dir: bool,
    is_reparse: bool,
    is_cloud: bool,
    size: u64,
    mtime: u64,
    ctime: u64,
    links: u32,
    final_path: Option<PathBuf>,
}

/// Opens `path` without following links (using `FILE_READ_ATTRIBUTES` and full
/// sharing so we never collide with `IFileOperation` or other readers), reads
/// its file info and final path, and closes the handle before returning.
#[cfg(windows)]
fn inspect_file_no_follow(path: &Path) -> std::io::Result<FileDetails> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = platform::open_no_follow(
        path,
        FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        true,
    )?;
    let h = file.as_raw_handle();
    let info = platform::file_info_by_handle(h)?;
    let real = final_path(h);
    drop(file);
    Ok(FileDetails {
        is_dir: info.is_dir,
        is_reparse: info.is_reparse,
        is_cloud: info.is_cloud,
        size: info.size,
        mtime: info.mtime,
        ctime: info.ctime,
        links: info.links,
        final_path: real,
    })
}

#[cfg(not(windows))]
fn inspect_file_no_follow(path: &Path) -> std::io::Result<FileDetails> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::symlink_metadata(path)?;
    let reparse = is_reparse(&m);
    let real = if reparse {
        None
    } else {
        fs::canonicalize(path).ok()
    };
    Ok(FileDetails {
        is_dir: m.file_type().is_dir(),
        is_reparse: reparse,
        is_cloud: false,
        size: m.len(),
        mtime: unix_secs(m.modified()),
        ctime: unix_secs(m.created()),
        links: m.nlink().min(u32::MAX as u64) as u32,
        final_path: real,
    })
}

fn hard_link_count(path: &Path) -> std::io::Result<u32> {
    Ok(inspect_file_no_follow(path)?.links)
}

#[cfg(windows)]
fn long_path_or_self(p: &Path) -> PathBuf {
    long_path(p)
}

#[cfg(not(windows))]
fn long_path_or_self(p: &Path) -> PathBuf {
    p.to_path_buf()
}

/// Re-verifies an item immediately before it is moved to the Recycle Bin
/// (inside `IFileOperationProgressSink::PreDeleteItem` on Windows). All
/// validation handles are closed before returning so `IFileOperation` never
/// hits a sharing violation.
fn validate_recycle_item(
    item_path: &Path,
    expected_long: &Path,
    expected_norm: &str,
    shown_name: &str,
    is_dir: bool,
    expected_files: u64,
    limits: Limits,
) -> platform::RecycleCheck {
    use platform::RecycleCheck;
    let d = match inspect_file_no_follow(item_path) {
        Ok(d) => d,
        Err(e) => return RecycleCheck::Failed(e),
    };
    let item_norm = norm(&long_path_or_self(item_path));
    if !is_dir {
        if d.is_cloud {
            return RecycleCheck::Cloud;
        }
        if d.is_dir || d.is_reparse {
            return RecycleCheck::Changed(d.size);
        }
        if d.links > 1 {
            return RecycleCheck::Linked;
        }
        match d.final_path {
            Some(real) if norm(&real) == expected_norm => {}
            _ => {
                return RecycleCheck::Failed(std::io::Error::other(
                    "it moved while Mopper was checking it",
                ))
            }
        }
        if d.size != limits.max || !limits.allow(shown_name, d.size, d.mtime, d.ctime) {
            return RecycleCheck::Changed(d.size);
        }
        return RecycleCheck::Allow;
    }

    // Whole-folder recycle: either the folder itself or a child visited
    // recursively by `IFileOperation`.
    if item_norm == expected_norm {
        if !d.is_dir || d.is_reparse {
            return RecycleCheck::Changed(d.size);
        }
        match d.final_path {
            Some(real) if norm(&real) == expected_norm => {}
            _ => {
                return RecycleCheck::Failed(std::io::Error::other(
                    "it moved while Mopper was checking it",
                ))
            }
        }
        let Some(m) = measure(item_path, None) else {
            return RecycleCheck::Changed(0);
        };
        if m.hard_links > 0 {
            return RecycleCheck::Linked;
        }
        if m.links > 0 || m.unreadable > 0 {
            return RecycleCheck::Changed(m.bytes);
        }
        if m.cloud {
            return RecycleCheck::Cloud;
        }
        if (m.files > 0 && !limits.allow("", m.bytes, m.newest_m, m.newest_c))
            || m.bytes != limits.max
            || m.files != expected_files
        {
            return RecycleCheck::Changed(m.bytes);
        }
        RecycleCheck::Allow
    } else {
        if d.is_reparse {
            return RecycleCheck::Changed(d.size);
        }
        match d.final_path {
            Some(real) if norm(&real) == item_norm && is_within(&real, expected_long) => {}
            _ => {
                return RecycleCheck::Failed(std::io::Error::other(
                    "it moved while Mopper was checking it",
                ))
            }
        }
        if d.is_dir {
            return RecycleCheck::Allow;
        }
        if d.is_cloud {
            return RecycleCheck::Cloud;
        }
        if d.links > 1 {
            return RecycleCheck::Linked;
        }
        if !limits.allow("", d.size, d.mtime, d.ctime) {
            return RecycleCheck::Changed(d.size);
        }
        RecycleCheck::Allow
    }
}

/// What a file deleted for good must still be, checked through the handle
/// that deletes it.
#[derive(Clone, Copy)]
struct Limits {
    /// No bigger than this.
    max: u64,
    /// Last changed before this Unix time, for age-limited rules (0 = no limit).
    cutoff: u64,
    /// Created and last changed before this Unix time (u64::MAX = not checked).
    before: u64,
}

impl Limits {
    fn allow(&self, name: &str, size: u64, mtime: u64, ctime: u64) -> bool {
        size <= self.max
            && rules::covers(&[], self.cutoff, name, mtime, ctime)
            && (self.before == u64::MAX
                || (mtime != 0 && mtime < self.before && (ctime == 0 || ctime < self.before)))
    }
}

/// What happened to one file.
#[derive(Debug)]
enum Removal {
    /// Deleted; its size, read through the handle that deleted it.
    Deleted(u64),
    /// No longer a plain file, bigger than allowed, or too new. Left.
    Changed(u64),
    /// It has more than one name (hard links). Left.
    Linked,
    /// Windows refused. Left.
    Failed(std::io::Error),
}

/// Opens `dir\name` without following links and without letting anyone else
/// write to, rename or delete it while it is open; checks through that handle
/// that it is a plain file with one name, directly in `dir`, within `limits`;
/// then deletes it through the same handle. The file checked is the file
/// deleted, at the size checked.
#[cfg(windows)]
fn remove_checked(dir: &Path, name: &str, limits: Limits) -> Removal {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, SYNCHRONIZE,
    };
    let path = dir.join(name);
    let file = match platform::open_no_follow(
        &path,
        DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_SHARE_READ,
        false,
    ) {
        Ok(f) => f,
        Err(e) => return Removal::Failed(e),
    };
    let h = file.as_raw_handle();
    let info = match platform::file_info_by_handle(h) {
        Ok(info) => info,
        Err(e) => return Removal::Failed(e),
    };
    // Cloud-only (OneDrive) files are reparse points too, so this leaves them.
    if info.is_dir || info.is_reparse || !limits.allow(name, info.size, info.mtime, info.ctime) {
        return Removal::Changed(info.size);
    }
    if info.links > 1 {
        return Removal::Linked;
    }
    if !platform::matches_final_path(h, dir, name) {
        return Removal::Failed(std::io::Error::other(
            "it moved while Mopper was checking it",
        ));
    }
    hook("opened", dir, name);
    if let Err(e) = platform::delete_by_handle(h) {
        return Removal::Failed(e);
    }
    drop(file);
    Removal::Deleted(info.size)
}

/// Development fallback (Linux): the same checks, but by path, so it does not
/// close the gap between checking and deleting. Mopper only cleans on Windows.
#[cfg(not(windows))]
fn remove_checked(dir: &Path, name: &str, limits: Limits) -> Removal {
    use std::os::unix::fs::MetadataExt;
    let path = dir.join(name);
    let m = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) => return Removal::Failed(e),
    };
    if !m.file_type().is_file()
        || !limits.allow(
            name,
            m.len(),
            m.mtime().max(0) as u64,
            unix_secs(m.created()),
        )
    {
        return Removal::Changed(m.len());
    }
    if m.nlink() > 1 {
        return Removal::Linked;
    }
    hook("opened", dir, name);
    match fs::remove_file(&path) {
        Ok(()) => Removal::Deleted(m.len()),
        Err(e) => Removal::Failed(e),
    }
}

/// `p` is written with plain names only (no `.` or `..`), and every folder on
/// the way to it, from the drive down, is a real folder and not a link. This
/// includes %LOCALAPPDATA% itself: if it is redirected, Mopper refuses.
fn chain(p: &Path) -> Result<(), Refused> {
    check_chain(p).map_err(|e| match e {
        ChainError::Linked => Refused::Linked(p.to_path_buf()),
        _ => Refused::FolderChanged(p.to_path_buf()),
    })
}

/// Open in another program, or locked: sharing violation (32) or lock
/// violation (33).
fn in_use(e: &std::io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33))
}

/// Access denied (5). On Windows this covers permissions, read-only files
/// (Mopper's delete doesn't override the read-only attribute), files already
/// being deleted and some files another program still has mapped; Mopper
/// can't tell which.
fn denied(e: &std::io::Error) -> bool {
    (cfg!(windows) && e.raw_os_error() == Some(5))
        || e.kind() == std::io::ErrorKind::PermissionDenied
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::{now_unix, Confidence, Group, Scope};

    fn finding(paths: Vec<PathBuf>, rule: &'static str) -> Finding {
        let r = rules::by_id(rule).unwrap();
        Finding {
            group: Group::CachesTemp,
            title: r.title.into(),
            app: r.app.into(),
            paths,
            bytes: 0,
            files: 0,
            newest: 0,
            confidence: Confidence::Verified,
            action: r.action(),
            consequence: String::new(),
            evidence: vec![],
            personal: vec![],
            inside: vec![],
            preselect: r.preselect,
            rebuilt: r.rebuilt,
            rule: Some(r.id),
            scope: Scope {
                min_age_days: r.min_age_days,
                only_files: r.only_files,
            },
            seen: vec![],
            measured_at: 0,
            unreadable: 0,
            exclude: vec![],
            denied: vec![],
            left_by: None,
        }
    }

    /// A finding from `rule` for `paths`, not yet measured.
    pub(crate) fn finding_for(paths: Vec<PathBuf>, rule: &'static str) -> Finding {
        finding(paths, rule)
    }

    /// The scan's own measurement of the finding's folders, as the button
    /// would show it.
    fn scan(f: &mut Finding) {
        f.measured_at = now_unix();
        let s = crate::scanner::measure_paths(
            &f.paths,
            f.scope,
            &std::sync::atomic::AtomicBool::new(false),
        );
        f.bytes = s.bytes;
        f.files = s.files;
        f.seen = s.seen;
    }

    /// A finding for `paths` measured by the scan right now.
    pub(crate) fn scanned(paths: Vec<PathBuf>) -> Finding {
        let mut f = finding(paths, "thumbnails");
        scan(&mut f);
        f
    }

    pub(crate) fn setup(tag: &str) -> (PathBuf, KnownDirs, PathBuf) {
        let base = std::env::temp_dir().join(format!("mopper-clean-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        // The rule's %LOCALAPPDATA%\Microsoft\Windows\Explorer.
        let explorer = local.join("Microsoft").join("Windows").join("Explorer");
        fs::create_dir_all(&explorer).unwrap();
        let dirs = KnownDirs {
            local_appdata: Some(local),
            ..Default::default()
        };
        (base, dirs, explorer)
    }

    #[test]
    fn deletes_only_the_cache_databases() {
        let (base, dirs, ex) = setup("only");
        for (n, len) in [
            ("thumbcache_32.db", 300),
            ("thumbcache_idx.db", 20),
            ("iconcache_16.db", 50),
        ] {
            fs::write(ex.join(n), vec![0u8; len]).unwrap();
        }
        // Neighbours that must survive.
        let keep = [
            "thumbcache_32.db.bak",
            "notes.db",
            "ExplorerStartupLog.etl",
            "iconcache.txt",
        ];
        for n in keep {
            fs::write(ex.join(n), b"keep").unwrap();
        }
        fs::create_dir_all(ex.join("thumbcache_dir.db")).unwrap();
        fs::write(ex.join("thumbcache_dir.db").join("inner.db"), b"keep").unwrap();
        let outside = base.join("precious.db");
        fs::write(&outside, b"mine").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, ex.join("thumbcache_link.db")).unwrap();

        let r = clean(&scanned(vec![ex.clone()]), &dirs, &base).unwrap();
        assert_eq!((r.deleted.files, r.deleted.bytes), (3, 370));
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        for n in keep {
            assert!(ex.join(n).exists(), "{n} must survive");
        }
        assert!(ex.join("thumbcache_dir.db").join("inner.db").exists());
        assert_eq!(fs::read(&outside).unwrap(), b"mine");
        #[cfg(unix)]
        assert!(
            fs::symlink_metadata(ex.join("thumbcache_link.db")).is_ok(),
            "links are left alone"
        );
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn refuses_other_rules_and_other_folders() {
        let (base, dirs, ex) = setup("refuse");
        fs::write(ex.join("thumbcache_32.db"), b"x").unwrap();
        // A rule without the cleanup switch.
        let f = finding(vec![ex.clone()], "windows-temp");
        assert_eq!(clean(&f, &dirs, &base).unwrap_err(), Refused::NotCleanable);
        // A finding not from a rule.
        let mut f = finding(vec![ex.clone()], "thumbnails");
        f.rule = None;
        assert_eq!(clean(&f, &dirs, &base).unwrap_err(), Refused::NotCleanable);
        // A scope that differs from the rule's.
        let mut f = finding(vec![ex.clone()], "thumbnails");
        f.scope.only_files = &[];
        assert_eq!(clean(&f, &dirs, &base).unwrap_err(), Refused::NotCleanable);
        // A folder the rule doesn't point to.
        let other = base.join("elsewhere");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("thumbcache_32.db"), b"x").unwrap();
        let f = finding(vec![other.clone()], "thumbnails");
        assert!(matches!(
            clean(&f, &dirs, &base),
            Err(Refused::FolderChanged(_))
        ));
        assert!(other.join("thumbcache_32.db").exists());
        assert!(
            ex.join("thumbcache_32.db").exists(),
            "nothing deleted on refusal"
        );
        fs::remove_dir_all(&base).unwrap();
    }

    // ---- Regression tests from the 2026-12 oversight hearing ----

    /// Paths in test output start at %TEMP%, so public CI logs don't show
    /// the runner's profile folder.
    pub(crate) fn rel(p: &Path) -> String {
        let t = std::env::temp_dir();
        match p.strip_prefix(&t) {
            Ok(r) => format!("%TEMP%{}{}", std::path::MAIN_SEPARATOR, r.display()),
            Err(_) => p.display().to_string(),
        }
    }

    /// The same for paths quoted inside messages, including the forms
    /// `{:?}` gives (once and nested), where each `\` is escaped, so CI logs
    /// never carry the runner's own folder names.
    pub(crate) fn rel_text(s: &str) -> String {
        let t = std::env::temp_dir().display().to_string();
        let t = t.trim_end_matches(['\\', '/']).to_string();
        let once = t.replace('\\', "\\\\");
        let twice = once.replace('\\', "\\\\");
        s.replace(&twice, "%TEMP%")
            .replace(&once, "%TEMP%")
            .replace(&t, "%TEMP%")
    }

    /// Test output quotes paths raw, through `{:?}` and through nested
    /// `{:?}`; none of them may name the temporary folder itself.
    #[test]
    fn test_output_names_no_temp_folder() {
        let p = std::env::temp_dir().join("mopper-x").join("y");
        let nested = format!(
            "{:?}",
            vec![format!("Phase({:?})", format!("Scanning {}", p.display()))]
        );
        let s = rel_text(&format!("{} {:?} {nested}", p.display(), p));
        let t = std::env::temp_dir().display().to_string();
        let t = t.trim_end_matches(['\\', '/']);
        eprintln!("SCRUB: {s}");
        assert!(
            !s.contains(t) && !s.contains(&t.replace('\\', "\\\\")),
            "{s}"
        );
        assert_eq!(s.matches("%TEMP%").count(), 3, "{s}");
    }

    fn outcome(r: &Result<Receipt, Refused>) -> String {
        match r {
            Ok(r) => format!("deleted {} file(s), {} B", r.deleted.files, r.deleted.bytes),
            Err(Refused::NotCleanable) => "refused: NotCleanable".into(),
            Err(Refused::FolderChanged(_)) => "refused: FolderChanged".into(),
            Err(Refused::Linked(_)) => "refused: Linked".into(),
            Err(e) => format!("refused: {e:?}"),
        }
    }

    pub(crate) fn listing(dir: &Path) -> Vec<(String, u64)> {
        let mut v: Vec<(String, u64)> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    e.metadata().map_or(0, |m| m.len()),
                )
            })
            .collect();
        v.sort();
        v
    }

    /// Cleaning `dir` panics right after `n` deletions, on any thread.
    pub(crate) fn stop_after(dir: &Path, n: u64) {
        FAIL_AFTER
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((dir.to_path_buf(), n));
    }

    pub(crate) fn dont_stop(dir: &Path) {
        FAIL_AFTER
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(d, _)| d != dir);
    }

    fn set_hook(f: impl FnMut(&str, &Path, &str) + 'static) {
        HOOK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
    }

    fn clear_faults() {
        HOOK.with(|h| *h.borrow_mut() = None);
        FAIL_LISTING_AT.with(|c| c.set(None));
        FAIL_DETAILS_OF.with(|c| *c.borrow_mut() = None);
        CLOUD_OF.with(|c| *c.borrow_mut() = None);
        FAIL_PROCESS_LIST.with(|c| c.set(false));
        NO_PROCESSES.with(|c| c.set(false));
    }

    #[test]
    fn leaves_files_that_arrived_after_the_scan() {
        let (base, dirs, ex) = setup("late");
        fs::write(ex.join("thumbcache_32.db"), vec![0u8; 300]).unwrap();
        let f = scanned(vec![ex.clone()]);
        fs::write(ex.join("thumbcache_2560.db"), vec![0u8; 5000]).unwrap();
        let r = clean(&f, &dirs, &base).unwrap();
        eprintln!("LATE FILE: shown {} B; deleted {} files, {} B; late file still there: {}; reported as new or grown: {:?}", f.bytes, r.deleted.files, r.deleted.bytes, ex.join("thumbcache_2560.db").exists(), r.changed);
        assert!(
            r.deleted.bytes <= f.bytes,
            "deleted {} B but the button showed {} B",
            r.deleted.bytes,
            f.bytes
        );
        assert!(
            ex.join("thumbcache_2560.db").exists(),
            "a file that arrived after the scan was deleted"
        );
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn leaves_files_that_grew_after_the_scan() {
        let (base, dirs, ex) = setup("grew");
        fs::write(ex.join("thumbcache_32.db"), vec![0u8; 300]).unwrap();
        fs::write(ex.join("thumbcache_idx.db"), vec![0u8; 20]).unwrap();
        let f = scanned(vec![ex.clone()]);
        fs::write(ex.join("thumbcache_32.db"), vec![0u8; 900]).unwrap();
        let r = clean(&f, &dirs, &base).unwrap();
        eprintln!("GROWN FILE: shown {} B; deleted {} files, {} B; grown file still there: {}; reported as new or grown: {:?}", f.bytes, r.deleted.files, r.deleted.bytes, ex.join("thumbcache_32.db").exists(), r.changed);
        assert!(
            r.deleted.bytes <= f.bytes,
            "deleted {} B but the button showed {} B",
            r.deleted.bytes,
            f.bytes
        );
        assert!(
            !ex.join("thumbcache_idx.db").exists(),
            "the unchanged file is deleted"
        );
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn refuses_paths_with_dot_components_and_accepts_a_trailing_separator() {
        let (base, dirs, ex) = setup("norm");
        let local = base.join("Local");
        let dotdot = local
            .join("Microsoft")
            .join("Windows")
            .join("..")
            .join("Windows")
            .join("Explorer");
        let dot = local
            .join("Microsoft")
            .join(".")
            .join("Windows")
            .join("Explorer");
        for p in [dotdot, dot] {
            fs::write(ex.join("thumbcache_32.db"), b"x").unwrap();
            let r = clean(&finding(vec![p.clone()], "thumbnails"), &dirs, &base);
            eprintln!("NORM {}: {}", rel(&p), outcome(&r));
            assert!(
                matches!(r, Err(Refused::FolderChanged(_))),
                "{}",
                p.display()
            );
            assert!(ex.join("thumbcache_32.db").exists());
        }
        let mut trailing = ex.clone().into_os_string();
        trailing.push(std::path::MAIN_SEPARATOR_STR);
        let r = clean(&scanned(vec![PathBuf::from(&trailing)]), &dirs, &base);
        eprintln!("NORM trailing separator: {}", outcome(&r));
        assert!(r.is_ok());
        fs::remove_dir_all(&base).unwrap();
    }

    /// Moves `from` to `to` and puts a link (a junction on Windows) at `from`.
    fn redirect(from: &Path, to: &Path) {
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::rename(from, to).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, from).unwrap();
        #[cfg(windows)]
        {
            let out = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(from)
                .arg(to)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "mklink /J: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let m = fs::symlink_metadata(from).unwrap();
        eprintln!(
            "JUNCTION {} -> {} (reparse point: {})",
            rel(from),
            rel(to),
            is_reparse(&m)
        );
    }

    fn unlink(link: &Path) {
        // Removes the link itself, never what it points to.
        #[cfg(unix)]
        fs::remove_file(link).unwrap();
        #[cfg(windows)]
        fs::remove_dir(link).unwrap();
    }

    /// The Explorer folder, one of its parents, or LOCALAPPDATA itself is a
    /// link to somewhere else: nothing there may be deleted.
    fn refuses_redirect_at(tag: &str, depth: usize) {
        let (base, dirs, ex) = setup(tag);
        fs::write(ex.join("thumbcache_32.db"), vec![0u8; 100]).unwrap();
        fs::write(ex.join("keep.txt"), b"keep").unwrap();
        // depth 0 = Explorer, 1 = Windows, 2 = Microsoft, 3 = Local.
        let mut from = ex.clone();
        for _ in 0..depth {
            from = from.parent().unwrap().to_path_buf();
        }
        let to = base.join("elsewhere").join(from.file_name().unwrap());
        let f = scanned(vec![ex.clone()]);
        redirect(&from, &to);
        let moved_ex = to.join(ex.strip_prefix(&from).unwrap());
        let r = clean(&f, &dirs, &base);
        let survived = moved_ex.join("thumbcache_32.db").exists();
        eprintln!("REDIRECT {tag}: link at {} -> {}; target thumbcache survived: {survived}; keep.txt survived: {}", rel(&from), outcome(&r), moved_ex.join("keep.txt").exists());
        if let Err(e) = &r {
            eprintln!("REDIRECT {tag}: dock text: {}", rel_text(&e.text()));
        }
        unlink(&from);
        assert!(
            matches!(r, Err(Refused::Linked(_))),
            "{tag}: not refused as a link"
        );
        assert!(survived, "{tag}: a file behind the link was deleted");
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn refuses_when_the_explorer_folder_is_a_link() {
        refuses_redirect_at("leaf", 0);
    }
    #[test]
    fn refuses_when_windows_folder_is_a_link() {
        refuses_redirect_at("windows", 1);
    }
    #[test]
    fn refuses_when_microsoft_folder_is_a_link() {
        refuses_redirect_at("microsoft", 2);
    }
    #[test]
    fn refuses_when_local_appdata_is_a_link() {
        refuses_redirect_at("base", 3);
    }

    /// A folder above the cache is swapped for a link after the folder-by-
    /// folder check and before the folder is held open: the final-path check
    /// in `pin` catches it, end to end through `clean`.
    #[test]
    fn refuses_a_folder_swapped_for_a_link_just_before_it_is_held() {
        let (base, dirs, ex) = setup("swap-before-pin");
        fs::write(ex.join("thumbcache_32.db"), vec![0u8; 100]).unwrap();
        let f = scanned(vec![ex.clone()]);
        let ms = base.join("Local").join("Microsoft");
        let moved = base.join("elsewhere").join("Microsoft");
        let (a, b) = (ms.clone(), moved.clone());
        set_hook(move |stage, _, _| {
            if stage == "before pin" {
                redirect(&a, &b);
            }
        });
        let r = clean(&f, &dirs, &base);
        clear_faults();
        let target = moved
            .join("Windows")
            .join("Explorer")
            .join("thumbcache_32.db");
        eprintln!(
            "SWAP BEFORE PIN: {}; file behind the link survived: {}",
            outcome(&r),
            target.exists()
        );
        unlink(&ms);
        assert!(matches!(r, Err(Refused::FolderChanged(_))));
        assert!(target.exists());
        fs::remove_dir_all(&base).unwrap();
    }

    /// The file is changed after it was listed and before it is opened for
    /// deletion. Mopper checks it again through the handle it deletes with.
    fn swap_after_listing(
        tag: &str,
        swap: impl Fn(&Path, &Path) -> String + 'static,
    ) -> (Result<Receipt, Refused>, PathBuf, PathBuf, PathBuf) {
        let (base, dirs, ex) = setup(tag);
        fs::write(ex.join("thumbcache_32.db"), vec![1u8; 300]).unwrap();
        let outside = base.join("precious.db");
        fs::write(&outside, vec![7u8; 100]).unwrap();
        let f = scanned(vec![ex.clone()]);
        let mut once = false;
        let out = outside.clone();
        set_hook(move |stage, dir, name| {
            if stage == "listed" && name == "thumbcache_32.db" && !once {
                once = true;
                let what = swap(&dir.join(name), &out);
                eprintln!("SWAP AFTER LISTING {}: {what}", name);
            }
        });
        let r = clean(&f, &dirs, &base);
        clear_faults();
        (r, base, ex, outside)
    }

    #[test]
    fn a_file_that_grew_after_listing_is_left() {
        let (r, base, ex, _) = swap_after_listing("swap-bigger", |p, _| {
            fs::write(p, vec![2u8; 900]).unwrap();
            "rewritten at 900 B (measured 300 B)".into()
        });
        let r = r.unwrap();
        eprintln!(
            "SWAP BIGGER: deleted {} B; changed {:?}; on disk {:?}",
            r.deleted.bytes,
            r.changed,
            listing(&ex)
        );
        assert_eq!(r.deleted.files, 0);
        assert_eq!(r.changed.names, vec![("thumbcache_32.db".to_string(), 900)]);
        assert_eq!(
            fs::metadata(ex.join("thumbcache_32.db")).unwrap().len(),
            900
        );
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_hard_link_to_an_outside_file_is_left() {
        let (r, base, ex, outside) = swap_after_listing("swap-hardlink", |p, out| {
            fs::remove_file(p).unwrap();
            fs::hard_link(out, p).unwrap();
            "replaced by a hard link to precious.db (100 B) outside the cache".into()
        });
        let r = r.unwrap();
        eprintln!("SWAP HARD LINK: deleted {} B; problems {:?}; precious.db intact: {}; link still there: {}", r.deleted.bytes, r.problems, fs::read(&outside).unwrap() == vec![7u8; 100], ex.join("thumbcache_32.db").exists());
        assert_eq!(r.deleted.files, 0);
        assert_eq!(fs::read(&outside).unwrap(), vec![7u8; 100]);
        assert_eq!(r.problems.len(), 1);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_symbolic_link_to_an_outside_file_is_left() {
        let (r, base, ex, outside) = swap_after_listing("swap-symlink", |p, out| {
            fs::remove_file(p).unwrap();
            #[cfg(unix)]
            let made = std::os::unix::fs::symlink(out, p);
            #[cfg(windows)]
            let made = std::os::windows::fs::symlink_file(out, p);
            match made {
                Ok(()) => "replaced by a symbolic link to precious.db outside the cache".into(),
                Err(e) => format!("couldn't make a symbolic link here ({e})"),
            }
        });
        let r = r.unwrap();
        let link = fs::symlink_metadata(ex.join("thumbcache_32.db")).is_ok();
        eprintln!("SWAP SYMLINK: deleted {} B; changed {:?}; precious.db intact: {}; link still there: {link}", r.deleted.bytes, r.changed, fs::read(&outside).unwrap() == vec![7u8; 100]);
        assert_eq!(r.deleted.files, 0);
        assert_eq!(fs::read(&outside).unwrap(), vec![7u8; 100]);
        fs::remove_dir_all(&base).unwrap();
    }

    /// The limit, shown rather than hidden: a different file with the same
    /// name and no bigger is deleted. The byte cap holds; the version doesn't.
    #[test]
    fn a_same_size_replacement_is_deleted_within_the_cap() {
        let (r, base, ex, outside) = swap_after_listing("swap-same", |p, _| {
            let tmp = p.with_extension("tmp");
            fs::write(&tmp, vec![3u8; 300]).unwrap();
            fs::rename(&tmp, p).unwrap();
            "replaced by a different 300 B file with the same name".into()
        });
        let r = r.unwrap();
        eprintln!("SWAP SAME SIZE: deleted {} file(s), {} B (button showed 300 B); on disk {:?}; precious.db intact: {}", r.deleted.files, r.deleted.bytes, listing(&ex), fs::read(&outside).unwrap() == vec![7u8; 100]);
        assert_eq!((r.deleted.files, r.deleted.bytes), (1, 300));
        fs::remove_dir_all(&base).unwrap();
    }

    /// While Mopper holds the file for deletion, nobody can write to, grow,
    /// rename or delete it, so the size checked is the size deleted (NTFS).
    #[cfg(windows)]
    #[test]
    fn a_file_held_for_deletion_cannot_be_changed() {
        let (base, dirs, ex) = setup("held");
        fs::write(ex.join("thumbcache_32.db"), vec![1u8; 300]).unwrap();
        let f = scanned(vec![ex.clone()]);
        let tries = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let t = tries.clone();
        set_hook(move |stage, dir, name| {
            if stage == "opened" {
                let p = dir.join(name);
                let append = fs::OpenOptions::new().append(true).open(&p).map(|_| ());
                let rewrite = fs::write(&p, vec![9u8; 5000]);
                let rename = fs::rename(&p, p.with_extension("moved"));
                let delete = fs::remove_file(&p);
                t.borrow_mut().push(format!("open to append -> {append:?}; rewrite at 5000 B -> {rewrite:?}; rename -> {rename:?}; delete by another caller -> {delete:?}"));
            }
        });
        let r = clean(&f, &dirs, &base).unwrap();
        clear_faults();
        for line in tries.borrow().iter() {
            eprintln!("HELD FOR DELETION: {line}");
        }
        eprintln!("HELD FOR DELETION: deleted {} file(s), {} B (button showed {} B); on disk afterwards {:?}", r.deleted.files, r.deleted.bytes, f.bytes, listing(&ex));
        assert_eq!((r.deleted.files, r.deleted.bytes), (1, 300));
        assert!(listing(&ex).is_empty());
        assert!(
            tries.borrow().iter().all(|l| !l.contains("Ok(())")),
            "something changed the file while it was held"
        );
        fs::remove_dir_all(&base).unwrap();
    }

    /// File Explorer-style lock: open without FILE_SHARE_DELETE.
    #[cfg(windows)]
    #[test]
    fn a_file_held_open_is_left_and_reported_in_use() {
        use std::os::windows::fs::OpenOptionsExt;
        let (base, dirs, ex) = setup("open");
        let p = ex.join("thumbcache_32.db");
        fs::write(&p, vec![0u8; 100]).unwrap();
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1 | 0x2)
            .open(&p)
            .unwrap();
        let r = clean(&scanned(vec![ex.clone()]), &dirs, &base).unwrap();
        eprintln!(
            "SHARING VIOLATION: deleted {}, in use {:?}, problems {:?}, still there: {}",
            r.deleted.files,
            r.in_use,
            r.problems,
            p.exists()
        );
        drop(held);
        assert!(p.exists());
        assert_eq!(r.in_use.count as usize, 1);
        fs::remove_dir_all(&base).unwrap();
    }

    /// A read-only cache file. Mopper deletes through its own handle and
    /// doesn't override the attribute, so the file is left and reported.
    /// For comparison, this toolchain's `std::fs::remove_file` is also tried
    /// on a separate read-only file outside the cache.
    #[cfg(windows)]
    #[test]
    fn a_read_only_file_is_left_and_reported() {
        use std::os::windows::fs::MetadataExt;
        let (base, dirs, ex) = setup("readonly");
        let p = ex.join("thumbcache_32.db");
        fs::write(&p, vec![0u8; 100]).unwrap();
        let mut perm = fs::metadata(&p).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&p, perm.clone()).unwrap();
        let f = scanned(vec![ex.clone()]);
        let before = fs::metadata(&p).unwrap().file_attributes();
        let r = clean(&f, &dirs, &base).unwrap();
        let after = fs::metadata(&p)
            .map(|m| format!("{:#x}", m.file_attributes()))
            .unwrap_or_else(|e| format!("gone ({e})"));
        eprintln!("READ-ONLY: attributes before {before:#x} (0x1 = read-only); Mopper deleted {}, denied {:?}, in use {:?}, problems {:?}; still there: {}; attributes after {after}", r.deleted.files, r.denied, r.in_use, r.problems, p.exists());
        let other = base.join("std-readonly.db");
        fs::write(&other, b"x").unwrap();
        fs::set_permissions(&other, perm).unwrap();
        let other_before = fs::metadata(&other).unwrap().file_attributes();
        let std_result = fs::remove_file(&other);
        eprintln!("READ-ONLY: for comparison, std::fs::remove_file on a read-only file (attributes {other_before:#x}) -> {std_result:?}; still there: {}", other.exists());
        assert!(p.exists(), "a read-only file was deleted");
        assert_eq!(before & 0x1, 0x1);
        assert_eq!(r.deleted.files, 0);
        assert!(r.in_use.is_empty(), "a read-only file is not 'in use'");
        assert_eq!(r.denied.count as usize, 1, "reported as refused by Windows");
        let mut perm = fs::metadata(&p).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        fs::set_permissions(&p, perm).unwrap();
        if other.exists() {
            let mut perm = fs::metadata(&other).unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            fs::set_permissions(&other, perm).unwrap();
        }
        fs::remove_dir_all(&base).unwrap();
    }

    /// Everyone is denied delete on the file and delete-child on the folder.
    #[cfg(windows)]
    #[test]
    fn a_file_windows_refuses_is_not_called_in_use() {
        let (base, dirs, ex) = setup("acl");
        let p = ex.join("thumbcache_32.db");
        fs::write(&p, vec![0u8; 100]).unwrap();
        let icacls = |args: &[&std::ffi::OsStr]| {
            let out = std::process::Command::new("icacls")
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "icacls {:?}: {}",
                args,
                String::from_utf8_lossy(&out.stdout)
            );
        };
        icacls(&[p.as_os_str(), "/deny".as_ref(), "*S-1-1-0:(DE)".as_ref()]);
        icacls(&[ex.as_os_str(), "/deny".as_ref(), "*S-1-1-0:(DC)".as_ref()]);
        let r = clean(&scanned(vec![ex.clone()]), &dirs, &base).unwrap();
        eprintln!(
            "ACL DENIED: deleted {}, in use {:?}, denied {:?}, problems {:?}, still there: {}",
            r.deleted.files,
            r.in_use,
            r.denied,
            r.problems,
            p.exists()
        );
        icacls(&[ex.as_os_str(), "/remove:d".as_ref(), "*S-1-1-0".as_ref()]);
        icacls(&[p.as_os_str(), "/remove:d".as_ref(), "*S-1-1-0".as_ref()]);
        assert!(p.exists());
        assert!(
            r.in_use.is_empty(),
            "access denied was reported as 'in use': {:?}",
            r.in_use
        );
        assert_eq!(r.denied.count as usize, 1, "reported as refused by Windows");
        fs::remove_dir_all(&base).unwrap();
    }

    /// Fault injection: the folder listing fails at its second entry.
    #[test]
    fn a_listing_that_stops_partway_is_reported() {
        let (base, dirs, ex) = setup("listing");
        for n in ["thumbcache_16.db", "thumbcache_32.db", "thumbcache_48.db"] {
            fs::write(ex.join(n), vec![0u8; 100]).unwrap();
        }
        let f = scanned(vec![ex.clone()]);
        let before = listing(&ex);
        FAIL_LISTING_AT.with(|c| c.set(Some(1)));
        let r = clean(&f, &dirs, &base).unwrap();
        clear_faults();
        let after = listing(&ex);
        eprintln!("LISTING FAILS AT ENTRY 2: before {before:?}; deleted {:?}; problems {:?}; after {after:?}", r.deleted, r.problems.iter().map(|p| rel_text(&p.message())).collect::<Vec<_>>());
        assert_eq!(r.deleted.files, 1);
        assert_eq!(r.problems.len(), 1);
        assert!(r.problems[0].contains("stopped listing"));
        assert_eq!(after.len(), 2);
        fs::remove_dir_all(&base).unwrap();
    }

    /// Fault injection: one matching file's details can't be read.
    #[test]
    fn a_file_whose_details_cant_be_read_is_reported() {
        let (base, dirs, ex) = setup("details");
        for n in ["thumbcache_16.db", "thumbcache_32.db"] {
            fs::write(ex.join(n), vec![0u8; 100]).unwrap();
        }
        let f = scanned(vec![ex.clone()]);
        let before = listing(&ex);
        FAIL_DETAILS_OF.with(|c| *c.borrow_mut() = Some("thumbcache_32.db".into()));
        let r = clean(&f, &dirs, &base).unwrap();
        clear_faults();
        let after = listing(&ex);
        eprintln!(
            "DETAILS UNREADABLE: before {before:?}; deleted {:?}; problems {:?}; after {after:?}",
            r.deleted, r.problems
        );
        assert_eq!(r.deleted.files, 1);
        assert_eq!(r.problems.len(), 1);
        assert_eq!(
            r.problems[0].message(),
            "thumbcache_32.db was left: Mopper couldn't read its details."
        );
        assert_eq!(r.problems[0].technical(), Some("test: details unreadable"));
        assert_eq!(after, vec![("thumbcache_32.db".to_string(), 100)]);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_recycle_bin_that_wont_start_is_noted_once_and_leaves_every_item() {
        let (base, mut dirs, _) = leftover_setup("temp-no-recycler");
        let temp = base.join("Temp");
        dirs.temp = Some(temp.clone());
        for name in ["a.tmp", "b.tmp", "c.tmp"] {
            write(&temp.join(name), 10);
            make_old(&temp.join(name));
        }
        settle();

        let now = now_unix();
        let mut f = finding(vec![temp.clone()], "user-temp");
        f.bytes = 30;
        f.files = 3;
        f.measured_at = now + 120;

        let log = Mutex::new(Log::default());
        let cancel = AtomicBool::new(false);
        let mut run = Run {
            f: &f,
            r: Receipt {
                measured: f.bytes,
                ..Default::default()
            },
            budget: f.bytes,
            cutoff: now + 60,
            log: &log,
            cancel: &cancel,
            at: temp.clone(),
            busy: Vec::new(),
            recycler: Some(Err(crate::errors::classify_io_error(
                &std::io::Error::other("test: no recycler"),
                crate::errors::IoContext::StartRecycleBin,
            ))),
        };

        run.recycle();

        assert!(run.r.recycled.is_empty(), "{:?}", run.r.recycled);
        assert!(run.r.deleted.is_empty(), "{:?}", run.r.deleted);
        assert_eq!(run.r.problems.len(), 1, "{:?}", run.r.problems);
        assert!(run.r.problems[0].contains("Recycle Bin couldn't be started"));
        for name in ["a.tmp", "b.tmp", "c.tmp"] {
            assert!(temp.join(name).exists(), "{name} must be left");
        }
        fs::remove_dir_all(&base).unwrap();
    }

    /// Fault injection: the cleaner stops (panics) after its first deletion.
    /// What it deleted before stopping is still known, matches the disk, and
    /// is what the dock says.
    #[test]
    fn an_interrupted_clean_still_reports_what_it_deleted() {
        let (base, dirs, ex) = setup("stop");
        for n in ["thumbcache_16.db", "thumbcache_32.db", "thumbcache_48.db"] {
            fs::write(ex.join(n), vec![0u8; 100]).unwrap();
        }
        let f = scanned(vec![ex.clone()]);
        let before = listing(&ex);
        let log = std::sync::Arc::new(Mutex::new(Log::default()));
        let (d, b) = (log.clone(), base.clone());
        stop_after(&ex, 1);
        let joined =
            std::thread::spawn(move || clean_logged(&f, &dirs, &b, &d, &AtomicBool::new(false)))
                .join();
        dont_stop(&ex);
        let log = log.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let after = listing(&ex);
        let (head, line) = crate::app::dock_after_stop(&log);
        eprintln!("INTERRUPTED: build: {}; cleaner thread ended in a panic: {}; before {before:?}; logged: {log:?}; after {after:?}", if cfg!(debug_assertions) { "debug" } else { "release" }, joined.is_err());
        eprintln!("INTERRUPTED: dock shows {head:?} / {line:?}");
        assert!(joined.is_err());
        assert_eq!(
            (log.deleted.count, log.deleted.files, log.deleted.bytes),
            (1, 1, 100)
        );
        assert!(log.recycled.is_empty());
        assert!(
            !ex.join(&log.deleted.names[0].0).exists(),
            "the logged file is really gone"
        );
        assert_eq!(after.len(), 2);
        assert_eq!(head, "Cleaning stopped partway");
        assert_eq!(
            line.iter()
                .map(|l| l.replace('\u{a0}', " "))
                .collect::<Vec<_>>(),
            vec![
                "Before it stopped: deleted 100 B".to_string(),
                "Scan again to see what's left".to_string()
            ]
        );
        fs::remove_dir_all(&base).unwrap();
    }

    /// While the cleaner holds the folder, nobody can move it or a folder
    /// above it, so it can't be swapped for a link mid-clean (NTFS).
    #[cfg(windows)]
    #[test]
    fn a_pinned_folder_and_its_parents_cannot_be_moved() {
        let (base, _dirs, ex) = setup("pin");
        let pinned = pin(&ex).expect("pins a real folder");
        let windows = ex.parent().unwrap().to_path_buf();
        let local = base.join("Local");
        let leaf = fs::rename(&ex, ex.with_file_name("Explorer2"));
        let up = fs::rename(&windows, windows.with_file_name("Windows2"));
        let top = fs::rename(&local, base.join("Local2"));
        eprintln!("PIN held: rename Explorer -> {leaf:?}; rename its parent Windows -> {up:?}; rename Local -> {top:?}");
        drop(pinned);
        let after = fs::rename(&ex, ex.with_file_name("Explorer2"));
        eprintln!("PIN released: rename Explorer -> {after:?}");
        assert!(leaf.is_err() && up.is_err() && top.is_err());
        assert!(after.is_ok());
        fs::remove_dir_all(&base).unwrap();
    }

    /// Asking Windows where the open folder really is catches a junction
    /// anywhere above it, even without the folder-by-folder check.
    #[cfg(windows)]
    #[test]
    fn pin_refuses_a_path_through_a_junction() {
        let (base, _dirs, ex) = setup("pinj");
        let ms = base.join("Local").join("Microsoft");
        let moved = base.join("elsewhere").join("Microsoft");
        redirect(&ms, &moved);
        let through = pin(&ex).map(|_| ());
        let direct = pin(&moved.join("Windows").join("Explorer")).map(|_| ());
        eprintln!("PIN through a junction: {through:?}; same folder by its real path: {direct:?}");
        unlink(&ms);
        assert!(matches!(through, Err(PinError::Moved)));
        assert!(direct.is_ok());
        fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_folder_replaced_by_a_link() {
        let (base, dirs, ex) = setup("link");
        let real = base.join("real");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("thumbcache_32.db"), b"x").unwrap();
        fs::remove_dir_all(&ex).unwrap();
        std::os::unix::fs::symlink(&real, &ex).unwrap();
        let f = finding(vec![ex.clone()], "thumbnails");
        assert!(matches!(clean(&f, &dirs, &base), Err(Refused::Linked(_))));
        assert!(real.join("thumbcache_32.db").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    // -------------------------------------- whole folders, the Recycle Bin --

    /// Waits into the next whole second: files written before this are then
    /// strictly older than a scan taken after it (times are whole seconds).
    pub(crate) fn settle() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_nanos(
            1_000_000_000 - now.subsec_nanos() as u64 + 20_000_000,
        ));
    }

    pub(crate) fn write(p: &Path, len: usize) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![7u8; len]).unwrap();
    }

    /// Changed ten days ago, and on Windows created then too. Elsewhere only
    /// the change time can be set.
    fn make_old(p: &Path) {
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 86_400);
        let times = fs::FileTimes::new().set_modified(then);
        #[cfg(windows)]
        let times = std::os::windows::fs::FileTimesExt::set_created(times, then);
        fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_times(times)
            .unwrap();
    }

    /// Whether this file system records when a file was created.
    fn birth_known(p: &Path) -> bool {
        fs::metadata(p).and_then(|m| m.created()).is_ok()
    }

    /// Everything under `dir`, relative, with sizes; folders end in `/`,
    /// links in `@`.
    pub(crate) fn tree(dir: &Path) -> Vec<(String, u64)> {
        fn walk(d: &Path, rel: &str, out: &mut Vec<(String, u64)>) {
            let Ok(rd) = fs::read_dir(d) else { return };
            for e in rd.flatten() {
                let name = format!("{rel}{}", e.file_name().to_string_lossy());
                let m = fs::symlink_metadata(e.path()).unwrap();
                if is_reparse(&m) {
                    out.push((format!("{name}@"), 0));
                } else if m.is_dir() {
                    out.push((format!("{name}/"), 0));
                    walk(&e.path(), &format!("{name}/"), out);
                } else {
                    out.push((name, m.len()));
                }
            }
        }
        let mut v = Vec::new();
        walk(dir, "", &mut v);
        v.sort();
        v
    }

    fn sep(s: &str) -> String {
        s.replace('/', std::path::MAIN_SEPARATOR_STR)
    }

    /// A test folder with Roaming AppData, where leftovers are looked for,
    /// and (off Windows) the stand-in for the Recycle Bin.
    pub(crate) fn leftover_setup(tag: &str) -> (PathBuf, KnownDirs, PathBuf) {
        let (base, mut dirs, _) = setup(tag);
        let roaming = base.join("Roaming");
        fs::create_dir_all(&roaming).unwrap();
        dirs.appdata = Some(roaming.clone());
        #[cfg(not(windows))]
        fs::create_dir_all(base.join(platform::TEST_BIN)).unwrap();
        (base, dirs, roaming)
    }

    #[test]
    fn recycle_respects_total_budget_when_first_file_grows() {
        let (base, dirs, roaming) = leftover_setup("budget-recheck");
        let lo = roaming.join("QzxBudgetCheck");
        write(&lo.join("target.bin"), 50);
        write(&lo.join("Other/next.bin"), 600);
        write(&lo.join("Saves/slot.sav"), 10);
        settle();
        let saves = crate::model::PersonalData {
            label: "Saved progress".into(),
            path: lo.join("Saves"),
            bytes: 10,
        };
        let f = leftover(&lo, vec![saves]);
        assert_eq!(f.reclaimable(), 650);
        settle();
        let mut once = false;
        set_hook(move |stage, parent, shown| {
            if stage == "before recycle" && shown == "target.bin" && !once {
                once = true;
                let p = parent.join(shown);
                let old = fs::metadata(&p).unwrap().modified().unwrap();
                let h = fs::OpenOptions::new().write(true).open(p).unwrap();
                h.set_len(500).unwrap();
                h.set_modified(old).unwrap();
            }
        });
        let receipt = clean(&f, &dirs, &base).unwrap();
        clear_faults();
        assert_eq!(fs::metadata(lo.join("target.bin")).unwrap().len(), 500);
        assert!(!lo.join("Other/next.bin").exists());
        assert!(lo.join("Saves/slot.sav").exists());
        assert_eq!(receipt.recycled.bytes, 600);
        assert_eq!(receipt.changed.bytes, 500);
        fs::remove_dir_all(&base).unwrap();
    }

    /// A leftover finding for `folder` as the scan makes one, measured now.
    pub(crate) fn leftover(folder: &Path, personal: Vec<crate::model::PersonalData>) -> Finding {
        let mut f = finding(vec![folder.to_path_buf()], "leftover");
        f.group = Group::Leftovers;
        f.confidence = Confidence::Possible;
        f.measured_at = now_unix();
        let s = crate::scanner::measure_paths(
            &f.paths,
            f.scope,
            &std::sync::atomic::AtomicBool::new(false),
        );
        f.bytes = s.bytes;
        f.files = s.files;
        f.unreadable = s.unreadable;
        f.personal = personal;
        f
    }

    /// Held by tests that start a fake `firefox.exe` and by tests that expect
    /// a Firefox clean to go ahead. Without it, a clean in one test can see
    /// another test's fake Firefox running and be refused (`AppRunning`).
    pub(crate) static FAKE_FIREFOX: Mutex<()> = Mutex::new(());

    pub(crate) fn fake_firefox_lock() -> std::sync::MutexGuard<'static, ()> {
        FAKE_FIREFOX.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Starts a program that waits, named `name`, from `dir`, so it shows up
    /// as a running program with that name started from that folder. Off
    /// Windows it's a copy of `sleep`; on Windows a copy of this test program
    /// running its waiting helper.
    pub(crate) fn run_as(dir: &Path, name: &str) -> std::process::Child {
        run_as_with(dir, name, |_| {})
    }

    /// [`run_as`], calling `before` with the program's path before it starts.
    fn run_as_with(dir: &Path, name: &str, before: impl FnOnce(&Path)) -> std::process::Child {
        fs::create_dir_all(dir).unwrap();
        let exe = dir.join(name);
        #[cfg(windows)]
        let (src, args, env) = (
            std::env::current_exe().unwrap(),
            vec!["clean::tests::zz_wait_helper", "--exact", "--ignored"],
            Some(("MOPPER_TEST_WAIT", "1")),
        );
        #[cfg(not(windows))]
        let (src, args, env): (PathBuf, Vec<&str>, Option<(&str, &str)>) =
            (PathBuf::from("/bin/sleep"), vec!["60"], None);
        // Copy and start under one lock: on Linux another test thread forking
        // while the copy's writable handle is open would make the spawn fail
        // with ETXTBSY ("Text file busy").
        static SPAWN_LOCK: Mutex<()> = Mutex::new(());
        let spawn_guard = SPAWN_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        fs::copy(&src, &exe).unwrap();
        before(&exe);
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Some((k, v)) = env {
            cmd.env(k, v);
        }
        let child = cmd.spawn().unwrap();
        drop(spawn_guard);
        // Until Windows lists it, it isn't "running" to Mopper either.
        let start = std::time::Instant::now();
        while !platform::running_processes()
            .unwrap()
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(name))
        {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(20),
                "{name} never showed up as running"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        child
    }

    pub(crate) fn stop(mut c: std::process::Child) {
        let _ = c.kill();
        let _ = c.wait();
    }

    /// Not a test: what [`run_as`] runs on Windows, a program that waits.
    #[test]
    #[ignore]
    fn zz_wait_helper() {
        if std::env::var_os("MOPPER_TEST_WAIT").is_some() {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }

    #[test]
    fn deletes_a_whole_cache_folder_but_only_what_the_scan_measured() {
        let (base, dirs, _) = setup("whole");
        let cache = dirs.local_appdata.as_ref().unwrap().join("D3DSCache");
        write(&cache.join("a.bin"), 100);
        write(&cache.join("game").join("b.bin"), 200);
        let outside = base.join("outside");
        write(&outside.join("mine.txt"), 50);
        write(&cache.join("shared").join("x"), 1);
        redirect(&cache.join("shared"), &outside.join("shared"));
        settle();
        let mut f = finding(vec![cache.clone()], "d3d-shaders");
        scan(&mut f);
        write(&cache.join("game").join("new.bin"), 40); // arrives after the scan
        let before = tree(&cache);
        let r = clean(&f, &dirs, &base).unwrap();
        let after = tree(&cache);
        eprintln!("WHOLE: scan {} B in {} files; before {before:?}; deleted {:?}; changed {:?}; problems {:?}; after {after:?}", f.bytes, f.files, r.deleted, r.changed, r.problems);
        assert_eq!(f.action, Action::DeleteNow);
        assert_eq!((f.files, f.bytes), (2, 300));
        assert_eq!((r.deleted.files, r.deleted.bytes), (2, 300));
        assert!(
            r.recycled.is_empty() && r.problems.is_empty(),
            "{:?}",
            r.problems
        );
        assert_eq!(
            r.changed.names,
            vec![(sep("game/new.bin"), 40)],
            "a file that arrived after the scan is left"
        );
        assert_eq!(
            after,
            vec![
                ("game/".into(), 0),
                ("game/new.bin".into(), 40),
                ("shared@".into(), 0)
            ]
        );
        assert_eq!(
            tree(&outside),
            vec![
                ("mine.txt".into(), 50),
                ("shared/".into(), 0),
                ("shared/x".into(), 1)
            ],
            "nothing through the link"
        );
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_whole_folder_clean_never_frees_more_than_it_showed() {
        let (base, dirs, _) = setup("cap-whole");
        let cache = dirs.local_appdata.as_ref().unwrap().join("D3DSCache");
        write(&cache.join("a.bin"), 100);
        write(&cache.join("b.bin"), 100);
        settle();
        let mut f = finding(vec![cache.clone()], "d3d-shaders");
        scan(&mut f);
        // Rewritten in place, bigger, with its old change time put back: by
        // its times alone it looks untouched.
        let a = cache.join("a.bin");
        let old = fs::metadata(&a).unwrap().modified().unwrap();
        let h = fs::OpenOptions::new().write(true).open(&a).unwrap();
        h.set_len(250).unwrap();
        h.set_modified(old).unwrap();
        drop(h);
        let r = clean(&f, &dirs, &base).unwrap();
        eprintln!(
            "CAP WHOLE: showed {} B; deleted {:?}; changed {:?}; on disk {:?}",
            f.bytes,
            r.deleted,
            r.changed,
            tree(&cache)
        );
        assert!(
            r.deleted.bytes <= f.bytes,
            "deleted {} B, showed {} B",
            r.deleted.bytes,
            f.bytes
        );
        assert_eq!(r.deleted.names, vec![("b.bin".to_string(), 100)]);
        assert_eq!(r.changed.names, vec![("a.bin".to_string(), 250)]);
        assert_eq!(fs::metadata(&a).unwrap().len(), 250);
        fs::remove_dir_all(&base).unwrap();
    }

    /// A nested subfolder inside a whole-folder cache is swapped for a link
    /// after the parent folder is listed and just before `open_folder` pins
    /// it: `pin()` catches the redirect, records a problem, and never descends.
    #[test]
    fn delete_tree_leaves_a_subfolder_swapped_for_a_link_before_pin() {
        let (base, dirs, _) = setup("tree-swap-sub");
        let cache = dirs.local_appdata.as_ref().unwrap().join("D3DSCache");
        let sub = cache.join("game");
        write(&cache.join("top.bin"), 100);
        write(&sub.join("shader.bin"), 200);
        settle();
        let mut f = finding(vec![cache.clone()], "d3d-shaders");
        scan(&mut f);
        let moved = base.join("elsewhere").join("game");
        let (a, b) = (sub.clone(), moved.clone());
        let mut once = false;
        set_hook(move |stage, dir, _| {
            if stage == "before pin" && dir == a && !once {
                once = true;
                redirect(&a, &b);
            }
        });
        let r = clean(&f, &dirs, &base).unwrap();
        clear_faults();
        let target = moved.join("shader.bin");
        let link_still_there = fs::symlink_metadata(&sub).is_ok();
        eprintln!(
            "TREE SWAP SUBFOLDER: deleted {:?}; problems {:?}; target survived: {}; link still there: {link_still_there}",
            r.deleted,
            r.problems,
            target.exists()
        );
        unlink(&sub);
        assert!(link_still_there);
        assert!(
            target.exists(),
            "a file behind the redirected subfolder was deleted"
        );
        assert_eq!(fs::metadata(&target).unwrap().len(), 200);
        assert_eq!((r.deleted.files, r.deleted.bytes), (1, 100));
        assert_eq!(
            r.problems,
            vec!["game changed while Mopper was cleaning, so it was left.".to_string()]
        );
        fs::remove_dir_all(&base).unwrap();
    }

    /// A nested file in a whole-folder cache is changed after it was listed
    /// and before it is opened for deletion inside `delete_tree`.
    fn swap_after_listing_in_tree(
        tag: &str,
        swap: impl Fn(&Path, &Path) -> String + 'static,
    ) -> (Result<Receipt, Refused>, PathBuf, PathBuf, PathBuf) {
        let (base, dirs, _) = setup(tag);
        let cache = dirs.local_appdata.as_ref().unwrap().join("D3DSCache");
        let nested = cache.join("game").join("shader.bin");
        write(&nested, 300);
        let outside = base.join("precious.bin");
        fs::write(&outside, vec![7u8; 100]).unwrap();
        settle();
        let mut f = finding(vec![cache.clone()], "d3d-shaders");
        scan(&mut f);
        let mut once = false;
        let out = outside.clone();
        set_hook(move |stage, dir, name| {
            if stage == "listed" && name == "shader.bin" && !once {
                once = true;
                let what = swap(&dir.join(name), &out);
                eprintln!("TREE SWAP AFTER LISTING {}: {what}", name);
            }
        });
        let r = clean(&f, &dirs, &base);
        clear_faults();
        (r, base, nested, outside)
    }

    #[test]
    fn delete_tree_leaves_a_nested_file_that_grew_after_listing() {
        let (r, base, nested, outside) = swap_after_listing_in_tree("tree-swap-bigger", |p, _| {
            fs::write(p, vec![2u8; 900]).unwrap();
            "rewritten at 900 B (measured 300 B)".into()
        });
        let r = r.unwrap();
        eprintln!(
            "TREE SWAP BIGGER: deleted {} B; changed {:?}; problems {:?}",
            r.deleted.bytes, r.changed, r.problems
        );
        assert_eq!(r.deleted.files, 0);
        assert_eq!(r.deleted.bytes, 0);
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert_eq!(r.changed.names, vec![(sep("game/shader.bin"), 900)]);
        assert_eq!(fs::metadata(&nested).unwrap().len(), 900);
        assert_eq!(fs::read(&outside).unwrap(), vec![7u8; 100]);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn delete_tree_leaves_a_nested_hard_link_to_an_outside_file() {
        let (r, base, nested, outside) =
            swap_after_listing_in_tree("tree-swap-hardlink", |p, out| {
                fs::remove_file(p).unwrap();
                fs::hard_link(out, p).unwrap();
                "replaced by a hard link to precious.bin (100 B) outside the cache".into()
            });
        let r = r.unwrap();
        eprintln!(
            "TREE SWAP HARD LINK: deleted {} B; problems {:?}; precious.bin intact: {}; link still there: {}",
            r.deleted.bytes,
            r.problems,
            fs::read(&outside).unwrap() == vec![7u8; 100],
            nested.exists()
        );
        assert_eq!(r.deleted.files, 0);
        assert_eq!(fs::read(&outside).unwrap(), vec![7u8; 100]);
        assert!(nested.exists());
        assert_eq!(r.problems.len(), 1);
        assert!(
            r.problems[0].contains(&sep("game/shader.bin")),
            "{:?}",
            r.problems
        );
        assert!(r.problems[0].contains("hard link"), "{:?}", r.problems);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn delete_tree_leaves_a_nested_symbolic_link_to_an_outside_file() {
        let (r, base, nested, outside) =
            swap_after_listing_in_tree("tree-swap-symlink", |p, out| {
                fs::remove_file(p).unwrap();
                #[cfg(unix)]
                let made = std::os::unix::fs::symlink(out, p);
                #[cfg(windows)]
                let made = std::os::windows::fs::symlink_file(out, p);
                match made {
                    Ok(()) => {
                        "replaced by a symbolic link to precious.bin outside the cache".into()
                    }
                    Err(e) => format!("couldn't make a symbolic link here ({e})"),
                }
            });
        let r = r.unwrap();
        let link = fs::symlink_metadata(&nested).is_ok();
        eprintln!(
            "TREE SWAP SYMLINK: deleted {} B; changed {:?}; precious.bin intact: {}; link still there: {link}",
            r.deleted.bytes,
            r.changed,
            fs::read(&outside).unwrap() == vec![7u8; 100]
        );
        assert_eq!(r.deleted.files, 0);
        assert_eq!(fs::read(&outside).unwrap(), vec![7u8; 100]);
        #[cfg(unix)]
        assert!(link);
        if link {
            assert_eq!(r.changed.names.len(), 1);
            assert_eq!(r.changed.names[0].0, sep("game/shader.bin"));
        }
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn recycles_a_leftover_folder_as_one_item() {
        let (base, dirs, roaming) = leftover_setup("lo-whole");
        let lo = roaming.join("Qzxvwkjq");
        write(&lo.join("settings.ini"), 30);
        write(&lo.join("logs").join("a.log"), 70);
        settle();
        let f = leftover(&lo, vec![]);
        let r = clean(&f, &dirs, &base).unwrap();
        eprintln!(
            "LEFTOVER WHOLE: {} B in {} files; recycled {:?}; problems {:?}; still there: {}",
            f.bytes,
            f.files,
            r.recycled,
            r.problems,
            lo.exists()
        );
        assert_eq!(f.action, Action::Recycle);
        assert_eq!(
            (r.recycled.count, r.recycled.files, r.recycled.bytes),
            (1, 2, 100)
        );
        assert!(
            r.deleted.is_empty() && r.left().0 == 0 && r.problems.is_empty(),
            "{}",
            rel_text(&format!("{r:?}"))
        );
        assert!(!lo.exists());
        #[cfg(not(windows))]
        {
            let bin = tree(&base.join(platform::TEST_BIN));
            assert!(
                bin.iter()
                    .any(|(n, len)| n.ends_with("-Qzxvwkjq/settings.ini") && *len == 30),
                "{bin:?}"
            );
        }
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn recycles_around_personal_data_and_links_in_a_leftover() {
        let (base, dirs, roaming) = leftover_setup("lo-keep");
        let lo = roaming.join("Qzxvwkjr");
        write(&lo.join("cache").join("c.bin"), 100);
        write(&lo.join("Saves").join("slot1.sav"), 40);
        write(&lo.join("top.cfg"), 10);
        write(&lo.join("shared").join("mine.txt"), 5);
        let outside = base.join("elsewhere");
        redirect(&lo.join("shared"), &outside);
        settle();
        let saves = crate::model::PersonalData {
            label: "Saved progress".into(),
            path: lo.join("Saves"),
            bytes: 40,
        };
        let f = leftover(&lo, vec![saves]);
        let r = clean(&f, &dirs, &base).unwrap();
        let after = tree(&lo);
        eprintln!(
            "LEFTOVER KEEP: recycled {:?}; kept {:?}; problems {:?}; after {after:?}",
            r.recycled, r.kept, r.problems
        );
        assert_eq!((r.recycled.files, r.recycled.bytes), (2, 110));
        assert_eq!(r.kept.names, vec![("Saves".to_string(), 40)]);
        assert_eq!(
            after,
            vec![
                ("Saves/".into(), 0),
                ("Saves/slot1.sav".into(), 40),
                ("shared@".into(), 0)
            ]
        );
        assert_eq!(
            tree(&outside),
            vec![("mine.txt".into(), 5)],
            "nothing through the link"
        );
        fs::remove_dir_all(&base).unwrap();
    }

    /// A folder with a link inside isn't recycled as one item: Mopper goes in
    /// and leaves the link where it is.
    #[test]
    fn a_leftover_with_a_link_inside_is_recycled_around_it() {
        let (base, dirs, roaming) = leftover_setup("lo-link");
        let lo = roaming.join("Qzxvwkjv");
        write(&lo.join("a.bin"), 10);
        write(&lo.join("deep").join("shared").join("mine.txt"), 5);
        let outside = base.join("elsewhere");
        redirect(&lo.join("deep").join("shared"), &outside);
        settle();
        let f = leftover(&lo, vec![]);
        let r = clean(&f, &dirs, &base).unwrap();
        let after = tree(&lo);
        eprintln!(
            "LEFTOVER LINK: recycled {:?}; problems {:?}; after {after:?}",
            r.recycled, r.problems
        );
        assert_eq!((r.recycled.count, r.recycled.bytes), (1, 10));
        assert_eq!(after, vec![("deep/".into(), 0), ("deep/shared@".into(), 0)]);
        assert_eq!(tree(&outside), vec![("mine.txt".into(), 5)]);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_leftover_with_a_changed_file_recycles_the_rest() {
        let (base, dirs, roaming) = leftover_setup("lo-changed");
        let lo = roaming.join("Qzxvwkja");
        write(&lo.join("ok.bin"), 100);
        write(&lo.join("sub").join("old.bin"), 60);
        write(&lo.join("clean_sub").join("x.bin"), 40);
        settle();
        let f = leftover(&lo, vec![]);
        write(&lo.join("sub").join("new.bin"), 50); // arrives after the scan
        let r = clean(&f, &dirs, &base).unwrap();
        let after = tree(&lo);
        eprintln!(
            "LEFTOVER CHANGED: recycled {:?}; changed {:?}; problems {:?}; after {after:?}",
            r.recycled, r.changed, r.problems
        );
        assert_eq!(
            (r.recycled.count, r.recycled.files, r.recycled.bytes),
            (3, 3, 200)
        );
        assert_eq!(r.changed.names, vec![(sep("sub/new.bin"), 50)]);
        assert!(r.problems.is_empty(), "{}", rel_text(&format!("{r:?}")));
        assert_eq!(after, vec![("sub/".into(), 0), ("sub/new.bin".into(), 50)]);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_leftover_with_an_over_budget_file_recycles_within_budget() {
        let (base, dirs, roaming) = leftover_setup("lo-budget");
        let lo = roaming.join("Qzxvwkjb");
        write(&lo.join("a.bin"), 100);
        write(&lo.join("b.bin"), 100);
        settle();
        let f = leftover(&lo, vec![]);
        // Rewritten in place, bigger than the whole measured budget, with its
        // old change time put back so only the budget check catches it.
        let a = lo.join("a.bin");
        let old = fs::metadata(&a).unwrap().modified().unwrap();
        let h = fs::OpenOptions::new().write(true).open(&a).unwrap();
        h.set_len(250).unwrap();
        h.set_modified(old).unwrap();
        drop(h);
        let r = clean(&f, &dirs, &base).unwrap();
        let after = tree(&lo);
        eprintln!("LEFTOVER BUDGET: showed {} B; recycled {:?}; changed {:?}; problems {:?}; after {after:?}", f.bytes, r.recycled, r.changed, r.problems);
        assert!(
            r.recycled.bytes <= f.bytes,
            "recycled {} B, showed {} B",
            r.recycled.bytes,
            f.bytes
        );
        assert_eq!(r.recycled.names, vec![("b.bin".to_string(), 100)]);
        assert_eq!(r.changed.names, vec![("a.bin".to_string(), 250)]);
        assert!(r.problems.is_empty(), "{}", rel_text(&format!("{r:?}")));
        assert_eq!(after, vec![("a.bin".into(), 250)]);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_leftover_with_a_cloud_only_file_recycles_local_files() {
        let (base, dirs, roaming) = leftover_setup("lo-cloud");
        let lo = roaming.join("Qzxvwkjc");
        write(&lo.join("ok.bin"), 100);
        write(&lo.join("sub").join("local.bin"), 60);
        write(&lo.join("sub").join("cloud.bin"), 50);
        write(&lo.join("clean_sub").join("x.bin"), 40);
        settle();
        let f = leftover(&lo, vec![]);
        CLOUD_OF.with(|c| *c.borrow_mut() = Some("cloud.bin".into()));
        let r = clean(&f, &dirs, &base).unwrap();
        clear_faults();
        let after = tree(&lo);
        eprintln!(
            "LEFTOVER CLOUD: recycled {:?}; changed {:?}; problems {:?}; after {after:?}",
            r.recycled, r.changed, r.problems
        );
        assert_eq!(
            (r.recycled.count, r.recycled.files, r.recycled.bytes),
            (3, 3, 200)
        );
        assert!(r.changed.is_empty());
        assert_eq!(
            r.problems,
            vec![
                "sub holds files that are only in the cloud (OneDrive); Mopper left them."
                    .to_string()
            ]
        );
        assert_eq!(
            after,
            vec![("sub/".into(), 0), ("sub/cloud.bin".into(), 50)]
        );
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn an_age_limited_temp_subfolder_over_budget_falls_back_to_recycle_tree() {
        let (base, mut dirs, _) = leftover_setup("temp-budget");
        let temp = base.join("Temp");
        dirs.temp = Some(temp.clone());
        write(&temp.join("olddir").join("small.tmp"), 100);
        write(&temp.join("olddir").join("big.tmp"), 100);
        fs::create_dir_all(temp.join("olddir").join("empty")).unwrap();
        make_old(&temp.join("olddir").join("small.tmp"));
        make_old(&temp.join("olddir").join("big.tmp"));
        let ages_settable = cfg!(windows) || !birth_known(&temp.join("olddir").join("small.tmp"));
        settle();
        let mut f = finding(vec![temp.clone()], "user-temp");
        if ages_settable {
            scan(&mut f);
        } else {
            f.measured_at = now_unix();
            f.bytes = 200;
            f.files = 2;
        }
        // Grow big.tmp past the measured budget while keeping its old mtime so
        // recycle_tree considers olddir eligible whole and recycle_unit must
        // fall back to recycle_tree on budget overflow.
        let big = temp.join("olddir").join("big.tmp");
        let old = fs::metadata(&big).unwrap().modified().unwrap();
        let h = fs::OpenOptions::new().write(true).open(&big).unwrap();
        h.set_len(250).unwrap();
        h.set_modified(old).unwrap();
        drop(h);
        let r = if ages_settable {
            clean(&f, &dirs, &base).unwrap()
        } else {
            let log = Mutex::new(Log::default());
            let cancel = AtomicBool::new(false);
            let mut run = Run {
                f: &f,
                r: Receipt {
                    measured: f.bytes,
                    ..Default::default()
                },
                budget: f.reclaimable(),
                cutoff: f.measured_at,
                log: &log,
                cancel: &cancel,
                at: temp.clone(),
                busy: Vec::new(),
                recycler: None,
            };
            run.recycle();
            run.r
        };
        let after = tree(&temp);
        eprintln!("TEMP BUDGET: ages_settable={ages_settable}; recycled {:?}; changed {:?}; problems {:?}; after {after:?}", r.recycled, r.changed, r.problems);
        assert!(
            r.recycled.bytes <= f.bytes,
            "recycled {} B, showed {} B",
            r.recycled.bytes,
            f.bytes
        );
        assert_eq!(r.recycled.names, vec![(sep("olddir/small.tmp"), 100)]);
        assert_eq!(r.changed.names, vec![(sep("olddir/big.tmp"), 250)]);
        assert!(r.problems.is_empty(), "{}", rel_text(&format!("{r:?}")));
        // The empty subfolder stays because fallback used recycle_tree, not recycle_around.
        assert_eq!(
            after,
            vec![
                ("olddir/".into(), 0),
                ("olddir/big.tmp".into(), 250),
                ("olddir/empty/".into(), 0)
            ]
        );
        fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn what_windows_cant_recycle_is_left_not_deleted() {
        let (base, dirs, roaming) = leftover_setup("lo-nobin");
        let lo = roaming.join(format!("Qzxv {}", platform::TEST_NO_BIN));
        write(&lo.join("big.iso"), 500);
        settle();
        let f = leftover(&lo, vec![]);
        let r = clean(&f, &dirs, &base).unwrap();
        eprintln!(
            "NO BIN: no_bin {:?}; recycled {:?}; deleted {:?}",
            r.no_bin, r.recycled, r.deleted
        );
        assert_eq!((r.no_bin.count, r.no_bin.bytes), (1, 500));
        assert!(r.recycled.is_empty() && r.deleted.is_empty());
        assert_eq!(fs::metadata(lo.join("big.iso")).unwrap().len(), 500);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_leftover_an_app_now_claims_is_refused() {
        let (base, dirs, roaming) = leftover_setup("lo-installed");
        let lo = roaming.join("Qzxvwkjw");
        write(&lo.join("a.bin"), 10);
        settle();
        let f = leftover(&lo, vec![]);
        // A Start menu shortcut appears after the scan.
        write(
            &roaming
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Qzxvwkjw.lnk"),
            1,
        );
        let r = clean(&f, &dirs, &base);
        eprintln!(
            "NOW INSTALLED: {:?}",
            r.as_ref().map(|_| ()).map_err(|e| e.text())
        );
        assert_eq!(r.unwrap_err(), Refused::NowInstalled("Qzxvwkjw".into()));
        assert!(lo.join("a.bin").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn refuses_while_the_app_that_uses_it_runs() {
        let _firefox = fake_firefox_lock();
        let (base, dirs, _) = setup("running");
        let cache = dirs
            .local_appdata
            .as_ref()
            .unwrap()
            .join("Mozilla")
            .join("Firefox")
            .join("Profiles")
            .join("zzq.default")
            .join("cache2");
        write(&cache.join("entries").join("a"), 100);
        settle();
        let mut f = finding(vec![cache.clone()], "firefox");
        scan(&mut f);
        let child = run_as(&base.join("bin"), "firefox.exe");
        let refused = clean(&f, &dirs, &base);
        let left = cache.join("entries").join("a").exists();
        stop(child);
        let start = std::time::Instant::now();
        while platform::running_processes()
            .unwrap()
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case("firefox.exe"))
        {
            assert!(start.elapsed() < std::time::Duration::from_secs(20));
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let closed = clean(&f, &dirs, &base);
        eprintln!(
            "RUNNING: while open: {:?}; file left: {left}; after closing: {:?}",
            refused.as_ref().map(|_| ()).map_err(|e| e.text()),
            closed.as_ref().map(|r| (r.deleted.files, r.deleted.bytes))
        );
        assert!(
            matches!(&refused, Err(Refused::AppRunning { exe, app }) if exe.eq_ignore_ascii_case("firefox.exe") && app == "Mozilla Firefox"),
            "{refused:?}"
        );
        assert!(left);
        let closed = closed.unwrap();
        assert_eq!((closed.deleted.files, closed.deleted.bytes), (1, 100));
        fs::remove_dir_all(&base).unwrap();
    }

    /// If Windows won't list the running programs, a clean that depends on
    /// that list is refused with nothing touched; the thumbnail cache, which
    /// doesn't depend on it, still goes.
    #[test]
    fn when_running_programs_cant_be_listed_only_cleans_that_need_the_list_are_refused() {
        let (base, mut dirs, ex) = setup("no-proc-list");
        fs::write(ex.join("thumbcache_32.db"), vec![0u8; 300]).unwrap();
        let cache = dirs
            .local_appdata
            .as_ref()
            .unwrap()
            .join("Mozilla")
            .join("Firefox")
            .join("Profiles")
            .join("zzq.default")
            .join("cache2");
        write(&cache.join("entries").join("a"), 100);
        let temp = base.join("Temp");
        dirs.temp = Some(temp.clone());
        write(&temp.join("old.tmp"), 20);
        make_old(&temp.join("old.tmp"));
        settle();
        let mut thumbs = finding(vec![ex.clone()], "thumbnails");
        scan(&mut thumbs);
        let mut ff = finding(vec![cache.clone()], "firefox");
        scan(&mut ff);
        let mut tmp = finding(vec![temp.clone()], "user-temp");
        scan(&mut tmp);
        FAIL_PROCESS_LIST.with(|c| c.set(true));
        let firefox = clean(&ff, &dirs, &base);
        let recycle = clean(&tmp, &dirs, &base);
        let thumbnails = clean(&thumbs, &dirs, &base);
        clear_faults();
        eprintln!(
            "NO PROCESS LIST: firefox {:?}; temp {:?}; thumbnails deleted {:?}",
            firefox.as_ref().map(|_| ()).map_err(|e| e.text()),
            recycle.as_ref().map(|_| ()).map_err(|e| e.text()),
            thumbnails
                .as_ref()
                .map(|r| (r.deleted.files, r.deleted.bytes))
        );
        assert!(
            matches!(&firefox, Err(Refused::CantCheckRunning(e)) if e.technical() == Some("injected for a test") && !e.message().contains("injected for a test")),
            "{firefox:?}"
        );
        assert!(
            matches!(&recycle, Err(Refused::CantCheckRunning(_))),
            "{recycle:?}"
        );
        assert!(cache.join("entries").join("a").exists() && temp.join("old.tmp").exists());
        let thumbnails = thumbnails.unwrap();
        assert_eq!(
            (thumbnails.deleted.files, thumbnails.deleted.bytes),
            (1, 300)
        );
        assert!(!ex.join("thumbcache_32.db").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn refuses_a_leftover_a_program_is_running_from() {
        let (base, dirs, roaming) = leftover_setup("lo-running");
        let lo = roaming.join("Qzxvwkjt");
        write(&lo.join("data.bin"), 100);
        let child = run_as(&lo.join("bin"), "qzxtool.exe");
        settle();
        let f = leftover(&lo, vec![]);
        let r = clean(&f, &dirs, &base);
        stop(child);
        eprintln!(
            "RUNNING INSIDE: {:?}",
            r.as_ref().map(|_| ()).map_err(|e| e.text())
        );
        assert_eq!(r.unwrap_err(), Refused::RunningInside("qzxtool.exe".into()));
        assert!(lo.join("data.bin").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn recycles_only_temp_files_older_than_a_week() {
        let (base, mut dirs, _) = leftover_setup("temp-age");
        let temp = base.join("Temp");
        dirs.temp = Some(temp.clone());
        write(&temp.join("new.tmp"), 10);
        write(&temp.join("old.tmp"), 20);
        write(&temp.join("olddir").join("x.tmp"), 30);
        write(&temp.join("mixed").join("y.tmp"), 40);
        write(&temp.join("mixed").join("z.tmp"), 50);
        for p in ["old.tmp", "olddir/x.tmp", "mixed/y.tmp"] {
            make_old(&temp.join(sep(p)));
        }
        let ages_settable = cfg!(windows) || !birth_known(&temp.join("old.tmp"));
        settle();
        let mut f = finding(vec![temp.clone()], "user-temp");
        scan(&mut f);
        let r = clean(&f, &dirs, &base).unwrap();
        let after = tree(&temp);
        eprintln!("TEMP AGE: creation times settable or unknown here: {ages_settable}; scan {} B in {} files; recycled {:?}; problems {:?}; after {after:?}", f.bytes, f.files, r.recycled, r.problems);
        assert_eq!(f.action, Action::Recycle);
        assert!(
            r.deleted.is_empty() && r.problems.is_empty(),
            "{}",
            rel_text(&format!("{r:?}"))
        );
        if ages_settable {
            assert_eq!((f.files, f.bytes), (3, 90));
            // olddir goes as one item; mixed is gone into.
            assert_eq!(
                (r.recycled.count, r.recycled.files, r.recycled.bytes),
                (3, 3, 90)
            );
            assert_eq!(
                after,
                vec![
                    ("mixed/".into(), 0),
                    ("mixed/z.tmp".into(), 50),
                    ("new.tmp".into(), 10)
                ]
            );
        } else {
            // Every file was created today: none is old.
            assert_eq!((f.files, f.bytes), (0, 0));
            assert!(r.recycled.is_empty());
            assert_eq!(after.len(), 7);
        }
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn recycles_deep_temp_tree_without_re_walking_subtrees() {
        let (base, mut dirs, _) = leftover_setup("temp-deep");
        let base = long_path_or_self(&base);
        let temp = base.join("Temp");
        dirs.temp = Some(temp.clone());
        let depth = 20usize;
        let mut chain = temp.join("chain");
        let mut sibs = Vec::new();
        let mut ancestors = vec![temp.clone(), chain.clone()];
        for i in 0..depth {
            chain = chain.join(format!("d{i}"));
            ancestors.push(chain.clone());
            let old_file = chain.join(format!("old_{i}.tmp"));
            write(&old_file, 10);
            make_old(&old_file);
            let sib = chain.join(format!("sib_{i}"));
            let nested = sib.join("nested");
            let leaf = nested.join("leaf.tmp");
            write(&leaf, 20);
            make_old(&leaf);
            sibs.push((sib, nested));
        }
        let fresh = chain.join("fresh.tmp");
        write(&fresh, 15);

        let with_link = temp.join("with_link");
        ancestors.push(with_link.clone());
        let link_old = with_link.join("old.tmp");
        write(&link_old, 25);
        make_old(&link_old);
        let outside = base.join("outside_target");
        write(&outside.join("outside.tmp"), 30);
        make_old(&outside.join("outside.tmp"));
        let link_path = with_link.join("link_out");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link_path).unwrap();
        #[cfg(windows)]
        {
            let out = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link_path)
                .arg(&outside)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "mklink /J: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        let busy_dir = temp.join("busy_dir");
        write(&busy_dir.join("payload.dat"), 40);
        make_old(&busy_dir.join("payload.dat"));
        let child = run_as_with(&busy_dir, "zzqdeep.exe", make_old);

        let ages_settable = cfg!(windows) || !birth_known(&link_old);
        settle();
        let mut f = finding(vec![temp.clone()], "user-temp");
        scan(&mut f);

        let listed_start = crate::walk::LISTED.lock().unwrap().len();
        let t0 = std::time::Instant::now();
        let r = clean(&f, &dirs, &base).unwrap();
        let elapsed = t0.elapsed();
        stop(child);

        let listed_paths: Vec<PathBuf> =
            crate::walk::LISTED.lock().unwrap()[listed_start..].to_vec();
        let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut total_listed = 0usize;
        for p in &listed_paths {
            if is_within(p, &temp) {
                total_listed += 1;
                *counts.entry(norm(p)).or_default() += 1;
            }
            assert!(!is_within(p, &outside), "link target must never be listed");
        }
        let max_listed = counts.values().copied().max().unwrap_or(0);
        eprintln!(
            "DEEP TEMP: ages_settable={ages_settable}; total_listed={total_listed}; max_per_dir={max_listed}; elapsed={elapsed:?}; recycled={:?}; problems={:?}",
            r.recycled, r.problems
        );

        assert!(r.deleted.is_empty(), "{}", rel_text(&format!("{r:?}")));
        assert_eq!(
            r.problems,
            vec!["busy_dir was left: a program running now was started from there.".to_string()]
        );
        assert!(fresh.exists());
        assert!(busy_dir.join("payload.dat").exists());
        assert!(outside.join("outside.tmp").exists());
        assert!(fs::symlink_metadata(&link_path).is_ok());
        assert_eq!(
            counts.get(&norm(&busy_dir)).copied().unwrap_or(0),
            0,
            "busy folder must not be listed"
        );

        if ages_settable {
            let expected_items = (depth as u64) * 2 + 1;
            let expected_bytes = (depth as u64) * 30 + 25;
            assert_eq!(
                (r.recycled.count, r.recycled.files, r.recycled.bytes),
                (expected_items, expected_items, expected_bytes)
            );
            for (sib, nested) in &sibs {
                assert!(!sib.exists(), "old sibling should be recycled whole");
                assert_eq!(
                    counts.get(&norm(sib)).copied().unwrap_or(0),
                    2,
                    "whole-recycled folder listed for summary and final validation"
                );
                assert_eq!(
                    counts.get(&norm(nested)).copied().unwrap_or(0),
                    2,
                    "nested dir in whole-recycled folder listed for summary and final validation"
                );
            }
            assert!(!link_old.exists());
        } else {
            assert!(r.recycled.is_empty());
        }
        for anc in &ancestors {
            let n = counts.get(&norm(anc)).copied().unwrap_or(0);
            assert!(
                n <= 2,
                "non-whole ancestor listed {n} times (expected <= 2)"
            );
        }
        unlink(&link_path);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn recycle_tree_reuses_cached_subtree_summaries_for_whole_folders() {
        let (base, _dirs, _) = leftover_setup("temp-deep-whole");
        let base = long_path_or_self(&base);
        let temp = base.join("Temp");
        let depth = 20usize;
        let now = now_unix();
        let future = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(now + 3600);
        let set_future = |p: &Path| {
            let times = fs::FileTimes::new().set_modified(future);
            fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_times(times)
                .unwrap();
        };

        let mut chain = temp.join("chain");
        let mut sibs = Vec::new();
        let mut ancestors = vec![temp.clone(), chain.clone()];
        for i in 0..depth {
            chain = chain.join(format!("d{i}"));
            ancestors.push(chain.clone());
            let old_file = chain.join(format!("old_{i}.tmp"));
            write(&old_file, 10);
            make_old(&old_file);
            let sib = chain.join(format!("sib_{i}"));
            let nested = sib.join("nested");
            let leaf = nested.join("leaf.tmp");
            write(&leaf, 20);
            make_old(&leaf);
            sibs.push((sib, nested));
        }
        let fresh = chain.join("fresh.tmp");
        write(&fresh, 15);
        set_future(&fresh);

        let with_link = temp.join("with_link");
        ancestors.push(with_link.clone());
        let link_old = with_link.join("old.tmp");
        write(&link_old, 25);
        make_old(&link_old);
        let outside = base.join("outside_target");
        write(&outside.join("outside.tmp"), 30);
        make_old(&outside.join("outside.tmp"));
        let link_path = with_link.join("link_out");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link_path).unwrap();
        #[cfg(windows)]
        {
            let out = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link_path)
                .arg(&outside)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "mklink /J: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        let busy_dir = temp.join("busy_dir");
        write(&busy_dir.join("payload.dat"), 40);
        make_old(&busy_dir.join("payload.dat"));

        let expected_items = (depth as u64) * 2 + 1;
        let expected_bytes = (depth as u64) * 30 + 25;
        let mut f = finding(vec![temp.clone()], "user-temp");
        f.bytes = expected_bytes;
        f.files = expected_items;
        // Cutoff after current creation time so "old" files qualify on Linux
        // filesystems with immutable birth times too; `fresh.tmp` has a future
        // mtime above cutoff so it stays recent.
        f.measured_at = now + 120;

        let log = Mutex::new(Log::default());
        let cancel = AtomicBool::new(false);
        let mut run = Run {
            f: &f,
            r: Receipt {
                measured: f.bytes,
                ..Default::default()
            },
            budget: f.bytes,
            cutoff: now + 60,
            log: &log,
            cancel: &cancel,
            at: temp.clone(),
            busy: vec![busy_dir.clone()],
            recycler: None,
        };

        let listed_start = crate::walk::LISTED.lock().unwrap().len();
        let t0 = std::time::Instant::now();
        let summaries = measure_tree(&temp, &run.busy, run.cancel).unwrap();
        run.recycle_tree(&temp, "", 0, &summaries);
        let elapsed = t0.elapsed();

        let listed_paths: Vec<PathBuf> =
            crate::walk::LISTED.lock().unwrap()[listed_start..].to_vec();
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut total_listed = 0usize;
        for p in &listed_paths {
            if is_within(p, &temp) {
                total_listed += 1;
                *counts.entry(norm(p)).or_default() += 1;
            }
            assert!(!is_within(p, &outside), "link target must never be listed");
        }
        eprintln!(
            "DEEP TEMP WHOLE: total_listed={total_listed}; elapsed={elapsed:?}; recycled={:?}; problems={:?}",
            run.r.recycled, run.r.problems
        );

        assert!(
            run.r.deleted.is_empty(),
            "{}",
            rel_text(&format!("{:?}", run.r))
        );
        assert_eq!(
            run.r.problems,
            vec!["busy_dir was left: a program running now was started from there.".to_string()]
        );
        assert_eq!(
            (
                run.r.recycled.count,
                run.r.recycled.files,
                run.r.recycled.bytes
            ),
            (expected_items, expected_items, expected_bytes)
        );
        assert!(fresh.exists());
        assert!(!link_old.exists());
        assert!(busy_dir.join("payload.dat").exists());
        assert!(outside.join("outside.tmp").exists());
        assert!(fs::symlink_metadata(&link_path).is_ok());
        assert_eq!(
            counts.get(&norm(&busy_dir)).copied().unwrap_or(0),
            0,
            "busy folder must not be listed"
        );
        for (sib, nested) in &sibs {
            assert!(!sib.exists(), "old sibling should be recycled whole");
            assert_eq!(
                counts.get(&norm(sib)).copied().unwrap_or(0),
                2,
                "whole-recycled folder listed for summary and final validation"
            );
            assert_eq!(
                counts.get(&norm(nested)).copied().unwrap_or(0),
                2,
                "nested dir in whole-recycled folder listed for summary and final validation"
            );
        }
        for anc in &ancestors {
            let n = counts.get(&norm(anc)).copied().unwrap_or(0);
            assert!(
                n <= 2,
                "non-whole ancestor listed {n} times (expected <= 2)"
            );
        }
        unlink(&link_path);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn measure_tree_detects_hard_links_and_rolls_up_to_parents() {
        let (base, _, _) = leftover_setup("measure-tree-hardlink");
        let root = base.join("Temp");
        let parent = root.join("parent");
        let nested = parent.join("nested");
        let clean_sib = parent.join("clean_sib");
        write(&nested.join("normal.tmp"), 30);
        write(&clean_sib.join("ok.tmp"), 20);
        let outside = base.join("precious.bin");
        fs::write(&outside, vec![7u8; 50]).unwrap();
        fs::hard_link(&outside, nested.join("linked.tmp")).unwrap();

        let cancel = AtomicBool::new(false);
        let summaries = measure_tree(&root, &[], &cancel).expect("not cancelled");
        assert_eq!(summaries[&nested].hard_links, 1);
        assert_eq!(summaries[&parent].hard_links, 1);
        assert_eq!(summaries[&root].hard_links, 1);
        assert_eq!(summaries[&clean_sib].hard_links, 0);

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn measure_tree_detects_test_cloud_and_rolls_up_to_parents() {
        let (base, _, _) = leftover_setup("measure-tree-cloud");
        let root = base.join("Temp");
        let parent = root.join("parent");
        let nested = parent.join("nested");
        let clean_sib = parent.join("clean_sib");
        write(&nested.join("local.tmp"), 30);
        write(&nested.join("cloud.tmp"), 40);
        write(&clean_sib.join("ok.tmp"), 20);

        CLOUD_OF.with(|c| *c.borrow_mut() = Some("cloud.tmp".into()));
        let cancel = AtomicBool::new(false);
        let summaries = measure_tree(&root, &[], &cancel).expect("not cancelled");
        clear_faults();

        assert!(summaries[&nested].cloud);
        assert!(summaries[&parent].cloud);
        assert!(summaries[&root].cloud);
        assert!(!summaries[&clean_sib].cloud);

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn user_temp_subfolder_with_nested_hard_link_descends_and_recycles_siblings() {
        let (base, mut dirs, _) = leftover_setup("temp-nested-hardlink");
        let temp = base.join("Temp");
        dirs.temp = Some(temp.clone());
        let sub = temp.join("olddir");
        let nested = sub.join("nested");
        let clean_sib = sub.join("clean_sib");
        let outside = base.join("precious.bin");
        fs::write(&outside, vec![9u8; 60]).unwrap();
        fs::create_dir_all(&nested).unwrap();
        fs::hard_link(&outside, nested.join("linked.tmp")).unwrap();
        write(&nested.join("normal.tmp"), 35);
        write(&clean_sib.join("ok.tmp"), 25);
        make_old(&nested.join("linked.tmp"));
        make_old(&nested.join("normal.tmp"));
        make_old(&clean_sib.join("ok.tmp"));
        settle();

        let now = now_unix();
        let mut f = finding(vec![temp.clone()], "user-temp");
        f.bytes = 120;
        f.files = 3;
        f.measured_at = now + 120;

        let log = Mutex::new(Log::default());
        let cancel = AtomicBool::new(false);
        let mut run = Run {
            f: &f,
            r: Receipt {
                measured: f.bytes,
                ..Default::default()
            },
            budget: f.bytes,
            cutoff: now + 60,
            log: &log,
            cancel: &cancel,
            at: temp.clone(),
            busy: Vec::new(),
            recycler: None,
        };

        run.recycle();

        assert_eq!((run.r.recycled.files, run.r.recycled.bytes), (2, 60));
        assert!(!nested.join("normal.tmp").exists());
        assert!(!clean_sib.exists());
        assert!(nested.join("linked.tmp").exists());
        assert_eq!(fs::read(&outside).unwrap(), vec![9u8; 60]);
        assert_eq!(run.r.problems.len(), 1, "{:?}", run.r.problems);
        assert!(
            run.r.problems[0].contains("linked.tmp") && run.r.problems[0].contains("hard link"),
            "{:?}",
            run.r.problems
        );
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn user_temp_subfolder_with_test_cloud_recycles_local_siblings() {
        let (base, mut dirs, _) = leftover_setup("temp-cloud-descend");
        let temp = base.join("Temp");
        dirs.temp = Some(temp.clone());
        let sub = temp.join("olddir");
        let nested = sub.join("nested");
        let clean_sib = sub.join("clean_sib");
        write(&nested.join("local.tmp"), 35);
        write(&nested.join("cloud.tmp"), 45);
        write(&clean_sib.join("ok.tmp"), 25);
        make_old(&nested.join("local.tmp"));
        make_old(&nested.join("cloud.tmp"));
        make_old(&clean_sib.join("ok.tmp"));
        settle();

        let now = now_unix();
        let mut f = finding(vec![temp.clone()], "user-temp");
        f.bytes = 105;
        f.files = 3;
        f.measured_at = now + 120;

        let log = Mutex::new(Log::default());
        let cancel = AtomicBool::new(false);
        let mut run = Run {
            f: &f,
            r: Receipt {
                measured: f.bytes,
                ..Default::default()
            },
            budget: f.bytes,
            cutoff: now + 60,
            log: &log,
            cancel: &cancel,
            at: temp.clone(),
            busy: Vec::new(),
            recycler: None,
        };

        CLOUD_OF.with(|c| *c.borrow_mut() = Some("cloud.tmp".into()));
        run.recycle();
        clear_faults();

        assert_eq!((run.r.recycled.files, run.r.recycled.bytes), (2, 60));
        assert!(!nested.join("local.tmp").exists());
        assert!(!clean_sib.exists());
        assert!(nested.join("cloud.tmp").exists());
        assert!(
            run.r
                .problems
                .iter()
                .any(|p| p.contains("cloud (OneDrive)")),
            "{:?}",
            run.r.problems
        );
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn measure_and_measure_tree_exit_early_when_cancelled() {
        let (base, _, _) = leftover_setup("measure-cancel");
        let root = base.join("Temp");
        write(&root.join("a").join("one.tmp"), 10);
        write(&root.join("b").join("two.tmp"), 20);

        let cancel = AtomicBool::new(true);
        assert!(measure(&root, Some(&cancel)).is_none());
        assert!(measure_tree(&root, &[], &cancel).is_none());
        // `LISTED` is shared by every test running in parallel (and some
        // clear it), so check only for folders under this test's own root.
        let listed_here: Vec<PathBuf> = crate::walk::LISTED
            .lock()
            .unwrap()
            .iter()
            .filter(|p| is_within(p, &root))
            .cloned()
            .collect();
        assert!(
            listed_here.is_empty(),
            "cancelled measure/measure_tree must not walk directories: {listed_here:?}"
        );

        // Uncancelled walk still succeeds and returns full totals.
        cancel.store(false, Relaxed);
        let m = measure(&root, Some(&cancel)).expect("uncancelled measure");
        assert_eq!((m.files, m.bytes), (2, 30));
        let summaries = measure_tree(&root, &[], &cancel).expect("uncancelled measure_tree");
        assert_eq!((summaries[&root].files, summaries[&root].bytes), (2, 30));

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_temp_folder_a_running_program_started_from_is_left() {
        let (base, mut dirs, _) = leftover_setup("temp-busy");
        let temp = base.join("Temp");
        dirs.temp = Some(temp.clone());
        write(&temp.join("setup-zzq").join("payload.dat"), 20);
        make_old(&temp.join("setup-zzq").join("payload.dat"));
        let child = run_as_with(&temp.join("setup-zzq"), "zzqsetup.exe", make_old);
        settle();
        let mut f = finding(vec![temp.clone()], "user-temp");
        scan(&mut f);
        let r = clean(&f, &dirs, &base).unwrap();
        stop(child);
        eprintln!(
            "TEMP BUSY: recycled {:?}; problems {:?}; after {:?}",
            r.recycled,
            r.problems,
            tree(&temp)
        );
        assert!(r.recycled.is_empty());
        assert_eq!(
            r.problems,
            vec!["setup-zzq was left: a program running now was started from there.".to_string()]
        );
        assert!(temp.join("setup-zzq").join("payload.dat").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    /// The real Recycle Bin, with a file another program holds open: Windows
    /// refuses to move it, and Mopper reports it as in use.
    #[cfg(windows)]
    #[test]
    fn a_file_held_open_is_left_when_recycling() {
        use std::os::windows::fs::OpenOptionsExt;
        let (base, dirs, roaming) = leftover_setup("lo-held");
        let lo = roaming.join("Qzxvwkjx");
        write(&lo.join("held.bin"), 10);
        write(&lo.join("free.bin"), 20);
        write(&lo.join("Saves").join("s.sav"), 5);
        settle();
        let saves = crate::model::PersonalData {
            label: "Saved progress".into(),
            path: lo.join("Saves"),
            bytes: 5,
        };
        let f = leftover(&lo, vec![saves]);
        // FILE_SHARE_READ only: no one else may delete or move it.
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(lo.join("held.bin"))
            .unwrap();
        let r = clean(&f, &dirs, &base).unwrap();
        drop(held);
        eprintln!(
            "RECYCLE HELD: recycled {:?}; in use {:?}; denied {:?}; problems {:?}; after {:?}",
            r.recycled,
            r.in_use,
            r.denied,
            r.problems,
            tree(&lo)
        );
        assert_eq!(r.recycled.names, vec![("free.bin".to_string(), 20)]);
        assert_eq!(
            r.in_use.names,
            vec![("held.bin".to_string(), 10)],
            "{}",
            rel_text(&format!("{r:?}"))
        );
        assert!(lo.join("held.bin").exists() && !lo.join("free.bin").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    /// With `DECISION_28` off (the shipped default), every developer cache
    /// rule is read-only: `Finding::cleanable()` is false and `clean_logged`
    /// refuses with `Refused::NotCleanable` without touching any file.
    #[test]
    fn developer_caches_are_refused_when_decision_28_is_off() {
        let base = std::env::temp_dir().join(format!("mopper-dev-off-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        let roaming = base.join("Roaming");
        let profile = base.join("Profile");
        let cases: &[(&str, PathBuf)] = &[
            ("npm-cache", local.join("npm-cache")),
            ("pip-cache", local.join("pip").join("Cache")),
            (
                "cargo-cache",
                profile.join(".cargo").join("registry").join("cache"),
            ),
            ("nuget-cache", profile.join(".nuget").join("packages")),
            ("gradle-cache", profile.join(".gradle").join("caches")),
            ("yarn-cache", local.join("Yarn").join("Cache")),
            ("pnpm-cache", local.join("pnpm-cache")),
            ("uv-cache", local.join("uv").join("cache")),
            ("playwright-browsers", local.join("ms-playwright")),
        ];
        for (_, dir) in cases {
            write(&dir.join("cached.bin"), 64);
        }
        settle();
        let dirs = KnownDirs {
            local_appdata: Some(local),
            appdata: Some(roaming),
            userprofile: Some(profile),
            ..Default::default()
        };
        for (id, dir) in cases {
            let mut f = finding(vec![dir.clone()], id);
            scan(&mut f);
            assert!(
                !f.cleanable(),
                "{id} must not be cleanable when DECISION_28 is false"
            );
            let res = clean_logged(
                &f,
                &dirs,
                &base,
                &Mutex::new(Log::default()),
                &AtomicBool::new(false),
            );
            assert_eq!(
                res.unwrap_err(),
                Refused::NotCleanable,
                "{id} must be refused"
            );
            assert!(
                dir.join("cached.bin").exists(),
                "{id} file must remain untouched"
            );
        }
        fs::remove_dir_all(&base).unwrap();
    }

    /// With `DECISION_28` enabled in unit tests, `clean_logged` deletes only
    /// files inside allowed cache subdirectories, refuses while a `close_first`
    /// toolchain executable runs, and refuses if any parent folder is a link.
    #[test]
    fn developer_cache_cleanup_respects_scope_close_first_and_links() {
        let base = std::env::temp_dir().join(format!("mopper-dev-on-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        let profile = base.join("Profile");

        let gradle_caches = profile.join(".gradle").join("caches");
        let gradle_props = profile.join(".gradle").join("gradle.properties");
        write(&gradle_caches.join("modules").join("dep.jar"), 120);
        write(&gradle_props, 40);

        let pip_cache = local.join("pip").join("Cache");
        let pip_ini = local.join("pip").join("pip.ini");
        write(&pip_cache.join("wheel.whl"), 90);
        write(&pip_ini, 25);

        settle();
        let dirs = KnownDirs {
            local_appdata: Some(local.clone()),
            userprofile: Some(profile.clone()),
            ..Default::default()
        };

        rules::with_dev_cache_cleanup(true, || {
            // 1. Refused while close_first executable (`java.exe`) is running.
            let mut f_gradle = finding(vec![gradle_caches.clone()], "gradle-cache");
            scan(&mut f_gradle);
            assert!(f_gradle.cleanable());
            let child = run_as(&base.join("bin"), "java.exe");
            let refused = clean_logged(
                &f_gradle,
                &dirs,
                &base,
                &Mutex::new(Log::default()),
                &AtomicBool::new(false),
            );
            let left_while_running = gradle_caches.join("modules").join("dep.jar").exists();
            stop(child);
            let start = std::time::Instant::now();
            while platform::running_processes()
                .unwrap()
                .iter()
                .any(|p| p.name.eq_ignore_ascii_case("java.exe"))
            {
                assert!(start.elapsed() < std::time::Duration::from_secs(20));
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(
                matches!(&refused, Err(Refused::AppRunning { app, exe }) if app == "Gradle" && exe.eq_ignore_ascii_case("java.exe")),
                "{refused:?}"
            );
            assert!(
                left_while_running,
                "cache file must stay untouched while java.exe runs"
            );

            // 2. After closing java.exe, deletes only inside `.gradle\caches`,
            // leaving `.gradle\gradle.properties` untouched.
            let r = clean_logged(
                &f_gradle,
                &dirs,
                &base,
                &Mutex::new(Log::default()),
                &AtomicBool::new(false),
            )
            .unwrap();
            assert_eq!((r.deleted.files, r.deleted.bytes), (1, 120));
            assert!(!gradle_caches.join("modules").join("dep.jar").exists());
            assert!(
                gradle_props.exists(),
                "gradle.properties must not be touched"
            );

            // 3. pip-cache deletes only inside `pip\Cache`, leaving `pip\pip.ini`.
            let mut f_pip = finding(vec![pip_cache.clone()], "pip-cache");
            scan(&mut f_pip);
            let r_pip = clean_logged(
                &f_pip,
                &dirs,
                &base,
                &Mutex::new(Log::default()),
                &AtomicBool::new(false),
            )
            .unwrap();
            assert_eq!((r_pip.deleted.files, r_pip.deleted.bytes), (1, 90));
            assert!(!pip_cache.join("wheel.whl").exists());
            assert!(pip_ini.exists(), "pip.ini must not be touched");

            // 4. Parent folder replaced by a symlink/junction is refused.
            let real_gradle = base.join("real-gradle");
            write(&gradle_caches.join("keep.jar"), 80);
            settle();
            let dot_gradle = profile.join(".gradle");
            redirect(&dot_gradle, &real_gradle);
            let mut f_linked = finding(vec![gradle_caches.clone()], "gradle-cache");
            f_linked.bytes = 80;
            f_linked.files = 1;
            f_linked.measured_at = now_unix();
            let linked = clean_logged(
                &f_linked,
                &dirs,
                &base,
                &Mutex::new(Log::default()),
                &AtomicBool::new(false),
            );
            unlink(&dot_gradle);
            assert!(matches!(linked, Err(Refused::Linked(_))), "{linked:?}");
            assert!(
                real_gradle.join("caches").join("keep.jar").exists(),
                "linked target must never be deleted"
            );
        });

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn cooperative_cancel_stops_deletion_and_recycling_between_items() {
        // 1. Delete path (thumbnail cache): pre-cancelled stops before deleting any file.
        let (base, dirs, ex) = setup("cancel-del");
        for n in ["thumbcache_16.db", "thumbcache_32.db", "thumbcache_48.db"] {
            write(&ex.join(n), 100);
        }
        let f = scanned(vec![ex.clone()]);
        let cancel = AtomicBool::new(true);
        let log = Mutex::new(Log::default());
        let r = clean_logged(&f, &dirs, &base, &log, &cancel).unwrap();
        assert!(r.stopped, "expected stopped receipt");
        assert!(
            r.deleted.is_empty(),
            "no files deleted after cancel: {:?}",
            r.deleted
        );
        assert!(r.free_before.is_some() && r.free_after.is_some());
        assert!(
            r.problems
                .iter()
                .any(|p| p.contains("Stopped at your request.")),
            "{:?}",
            r.problems
        );
        assert_eq!(listing(&ex).len(), 3, "all files remain untouched");
        fs::remove_dir_all(&base).unwrap();

        // 2. Recycle path (leftover): pre-cancelled stops before recycling anything.
        let (base, dirs, roaming) = leftover_setup("cancel-rec");
        let lo = roaming.join("QzxCancelApp");
        write(&lo.join("a.bin"), 100);
        write(&lo.join("b.bin"), 200);
        settle();
        let f = leftover(&lo, vec![]);
        let cancel = AtomicBool::new(true);
        let log = Mutex::new(Log::default());
        let r = clean_logged(&f, &dirs, &base, &log, &cancel).unwrap();
        assert!(r.stopped, "expected stopped receipt for recycle");
        assert!(
            r.recycled.is_empty(),
            "nothing recycled after cancel: {:?}",
            r.recycled
        );
        assert!(
            r.problems
                .iter()
                .any(|p| p.contains("Stopped at your request.")),
            "{:?}",
            r.problems
        );
        assert!(lo.join("a.bin").exists() && lo.join("b.bin").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn batch_refreshes_authorization_for_each_finding() {
        let (base, dirs, roaming) = leftover_setup("batch-reuse");
        let local = dirs.local_appdata.as_ref().unwrap().clone();

        // Two Chromium-layout caches (one known app, one layout-only app) + a second known app.
        let brave_profile = local
            .join("BraveSoftware")
            .join("Brave-Browser")
            .join("User Data")
            .join("Default");
        write(&brave_profile.join("GPUCache").join("g.bin"), 40);
        write(&brave_profile.join("Cache").join("c.bin"), 60);

        let vivaldi_profile = local.join("Vivaldi").join("User Data").join("Default");
        write(&vivaldi_profile.join("GPUCache").join("g.bin"), 30);
        write(&vivaldi_profile.join("Code Cache").join("c.bin"), 50);

        let custom_profile = roaming.join("QzxElectronApp");
        write(&custom_profile.join("GPUCache").join("g.bin"), 25);
        write(&custom_profile.join("Cache").join("c.bin"), 35);

        // Two leftover folders.
        let lo1 = roaming.join("Qzxbatchone");
        write(&lo1.join("a.dat"), 80);
        let lo2 = roaming.join("Qzxbatchtwo");
        write(&lo2.join("b.dat"), 90);

        settle();

        let chromium_findings: Vec<Finding> = rules::find_chromium_caches(&dirs)
            .into_iter()
            .map(|c| {
                let mut f = finding(
                    c.dirs,
                    if c.known {
                        "chromium"
                    } else {
                        "chromium-layout"
                    },
                );
                f.app = c.app;
                if !c.known {
                    f.confidence = Confidence::Possible;
                }
                scan(&mut f);
                f
            })
            .collect();
        assert_eq!(chromium_findings.len(), 3, "expected 3 Chromium findings");

        let lo1_finding = leftover(&lo1, vec![]);
        let lo2_finding = leftover(&lo2, vec![]);

        let cancel = AtomicBool::new(false);
        let mut batch = CleanBatch::new();
        for f in &chromium_findings {
            let r = batch
                .clean_logged(f, &dirs, &base, &Mutex::new(Log::default()), &cancel)
                .unwrap();
            assert!(r.problems.is_empty(), "{:?}", r.problems);
            if f.action == Action::DeleteNow {
                assert_eq!(r.deleted.bytes, f.bytes);
            } else {
                assert_eq!(r.recycled.bytes, f.bytes);
            }
        }
        let r1 = batch
            .clean_logged(
                &lo1_finding,
                &dirs,
                &base,
                &Mutex::new(Log::default()),
                &cancel,
            )
            .unwrap();
        let r2 = batch
            .clean_logged(
                &lo2_finding,
                &dirs,
                &base,
                &Mutex::new(Log::default()),
                &cancel,
            )
            .unwrap();
        assert_eq!(r1.recycled.bytes, 80);
        assert_eq!(r2.recycled.bytes, 90);
        assert!(!lo1.exists() && !lo2.exists());

        assert_eq!(
            batch.counts,
            LookupCounts {
                chromium_caches: 3,
                leftover_candidates: 2,
                installed_apps: 2,
                shortcuts: 2,
                running_processes: 5,
            }
        );
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_leftover_holding_only_a_hard_link_is_not_recycled() {
        let (base, dirs, roaming) = leftover_setup("lo-hardlink-only");
        let lo = roaming.join("Qzxvwkjh");
        fs::create_dir_all(&lo).unwrap();
        let outside = base.join("precious.bin");
        fs::write(&outside, vec![9u8; 64]).unwrap();
        fs::hard_link(&outside, lo.join("linked.bin")).unwrap();
        settle();
        let f = leftover(&lo, vec![]);
        let r = clean(&f, &dirs, &base).unwrap();
        eprintln!(
            "RECYCLE HARDLINK ONLY: recycled {:?}; problems {:?}; after {:?}",
            r.recycled,
            r.problems,
            tree(&lo)
        );
        assert_eq!(r.recycled.files, 0, "hard-linked file must not be recycled");
        assert!(r.deleted.is_empty());
        assert_eq!(r.problems.len(), 1);
        assert!(r.problems[0].contains("hard link"), "{:?}", r.problems);
        assert!(lo.join("linked.bin").exists());
        assert_eq!(fs::read(&outside).unwrap(), vec![9u8; 64]);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn batch_with_only_thumbnails_triggers_zero_discovery_or_process_lookups() {
        let (base, dirs, ex) = setup("batch-thumbs");
        fs::write(ex.join("thumbcache_32.db"), vec![0u8; 200]).unwrap();
        let f = scanned(vec![ex.clone()]);

        let mut batch = CleanBatch::new();
        let r = batch
            .clean_logged(
                &f,
                &dirs,
                &base,
                &Mutex::new(Log::default()),
                &AtomicBool::new(false),
            )
            .unwrap();
        assert_eq!((r.deleted.files, r.deleted.bytes), (1, 200));
        assert_eq!(batch.counts, LookupCounts::default());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn batch_refreshes_running_processes_error_for_process_checked_findings() {
        let (base, dirs, roaming) = leftover_setup("batch-proc-err");
        let ex = dirs
            .local_appdata
            .as_ref()
            .unwrap()
            .join("Microsoft")
            .join("Windows")
            .join("Explorer");
        fs::write(ex.join("thumbcache_32.db"), vec![0u8; 120]).unwrap();
        let ff_cache = dirs
            .local_appdata
            .as_ref()
            .unwrap()
            .join("Mozilla")
            .join("Firefox")
            .join("Profiles")
            .join("zzq.default")
            .join("cache2");
        write(&ff_cache.join("entries").join("a"), 50);
        let lo = roaming.join("Qzxprocerr");
        write(&lo.join("data.bin"), 40);
        settle();

        let thumbs = scanned(vec![ex.clone()]);
        let mut ff = finding(vec![ff_cache.clone()], "firefox");
        scan(&mut ff);
        let lo_finding = leftover(&lo, vec![]);

        let cancel = AtomicBool::new(false);
        let mut batch = CleanBatch::new();
        FAIL_PROCESS_LIST.with(|c| c.set(true));
        let r_ff = batch.clean_logged(&ff, &dirs, &base, &Mutex::new(Log::default()), &cancel);
        let r_lo = batch.clean_logged(
            &lo_finding,
            &dirs,
            &base,
            &Mutex::new(Log::default()),
            &cancel,
        );
        let r_thumbs =
            batch.clean_logged(&thumbs, &dirs, &base, &Mutex::new(Log::default()), &cancel);
        clear_faults();

        assert!(
            matches!(&r_ff, Err(Refused::CantCheckRunning(e)) if e.technical() == Some("injected for a test") && !e.message().contains("injected for a test")),
            "{r_ff:?}"
        );
        assert!(
            matches!(&r_lo, Err(Refused::CantCheckRunning(e)) if e.technical() == Some("injected for a test") && !e.message().contains("injected for a test")),
            "{r_lo:?}"
        );
        assert_eq!(r_thumbs.unwrap().deleted.bytes, 120);
        assert!(ff_cache.join("entries").join("a").exists() && lo.join("data.bin").exists());
        assert_eq!(batch.counts.running_processes, 2);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_hard_linked_file_in_a_leftover_is_left_and_siblings_are_recycled() {
        let (base, dirs, roaming) = leftover_setup("lo-hardlink-mix");
        let lo = roaming.join("Qzxvwkji");
        write(&lo.join("normal.bin"), 40);
        let outside = base.join("precious.bin");
        fs::write(&outside, vec![5u8; 64]).unwrap();
        fs::hard_link(&outside, lo.join("linked.bin")).unwrap();
        settle();
        let f = leftover(&lo, vec![]);
        let r = clean(&f, &dirs, &base).unwrap();
        let after = tree(&lo);
        eprintln!(
            "RECYCLE HARDLINK MIX: recycled {:?}; problems {:?}; after {after:?}",
            r.recycled, r.problems
        );
        assert_eq!((r.recycled.files, r.recycled.bytes), (1, 40));
        assert_eq!(r.problems.len(), 1);
        assert!(r.problems[0].contains("hard link"), "{:?}", r.problems);
        assert_eq!(after, vec![("linked.bin".to_string(), 64)]);
        assert_eq!(fs::read(&outside).unwrap(), vec![5u8; 64]);
        fs::remove_dir_all(&base).unwrap();
    }

    /// Helper for TOCTOU tests on single-file recycle: creates a leftover with
    /// `Saves` (so individual files are recycled) and `target.bin` (50 B),
    /// then invokes `swap` at the `"before recycle"` hook for `target.bin`.
    fn swap_before_recycle(
        tag: &str,
        swap: impl Fn(&Path, &Path) -> String + 'static,
    ) -> (Receipt, PathBuf, PathBuf, PathBuf) {
        let (base, dirs, roaming) = leftover_setup(tag);
        let lo = roaming.join(format!("Qzxv{tag}"));
        write(&lo.join("target.bin"), 50);
        write(&lo.join("Saves").join("slot.sav"), 10);
        let outside = base.join("precious.bin");
        fs::write(&outside, vec![7u8; 40]).unwrap();
        settle();
        let saves = crate::model::PersonalData {
            label: "Saved progress".into(),
            path: lo.join("Saves"),
            bytes: 10,
        };
        let f = leftover(&lo, vec![saves]);
        settle();
        let mut once = false;
        let out = outside.clone();
        set_hook(move |stage, parent, shown| {
            if stage == "before recycle" && shown == "target.bin" && !once {
                once = true;
                let what = swap(&parent.join("target.bin"), &out);
                eprintln!("SWAP BEFORE RECYCLE {shown}: {what}");
            }
        });
        let r = clean(&f, &dirs, &base).unwrap();
        clear_faults();
        (r, base, lo, outside)
    }

    #[test]
    fn a_recycled_file_swapped_for_a_bigger_file_before_recycle_is_left() {
        let (r, base, lo, _) = swap_before_recycle("rbig", |p, _| {
            let old = fs::metadata(p).unwrap().modified().unwrap();
            let h = fs::OpenOptions::new().write(true).open(p).unwrap();
            h.set_len(500).unwrap();
            h.set_modified(old).unwrap();
            "rewritten at 500 B (measured 50 B)".into()
        });
        eprintln!(
            "RECYCLE SWAP BIGGER: recycled {:?}; changed {:?}; problems {:?}",
            r.recycled, r.changed, r.problems
        );
        assert_eq!(r.recycled.files, 0);
        assert_eq!(r.changed.names, vec![("target.bin".to_string(), 500)]);
        assert_eq!(fs::metadata(lo.join("target.bin")).unwrap().len(), 500);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_recycled_file_swapped_for_a_newer_file_before_recycle_is_left() {
        let (r, base, lo, _) = swap_before_recycle("rnew", |p, _| {
            fs::write(p, vec![3u8; 50]).unwrap();
            "replaced with a newer 50 B file".into()
        });
        eprintln!(
            "RECYCLE SWAP NEWER: recycled {:?}; changed {:?}; problems {:?}",
            r.recycled, r.changed, r.problems
        );
        assert_eq!(r.recycled.files, 0);
        assert_eq!(r.changed.names, vec![("target.bin".to_string(), 50)]);
        assert_eq!(fs::read(lo.join("target.bin")).unwrap(), vec![3u8; 50]);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_recycled_file_swapped_for_a_symlink_before_recycle_is_left() {
        let (r, base, lo, outside) = swap_before_recycle("rsym", |p, out| {
            fs::remove_file(p).unwrap();
            #[cfg(unix)]
            let made = std::os::unix::fs::symlink(out, p);
            #[cfg(windows)]
            let made = std::os::windows::fs::symlink_file(out, p);
            match made {
                Ok(()) => "replaced by a symbolic link to precious.bin".into(),
                Err(e) => format!("couldn't make a symbolic link here ({e})"),
            }
        });
        let link = fs::symlink_metadata(lo.join("target.bin")).is_ok();
        eprintln!("RECYCLE SWAP SYMLINK: recycled {:?}; changed {:?}; problems {:?}; link still there: {link}", r.recycled, r.changed, r.problems);
        assert_eq!(r.recycled.files, 0);
        assert_eq!(fs::read(&outside).unwrap(), vec![7u8; 40]);
        #[cfg(unix)]
        assert!(link);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_recycled_file_swapped_for_a_hard_link_before_recycle_is_left() {
        let (r, base, lo, outside) = swap_before_recycle("rhlink", |p, out| {
            fs::remove_file(p).unwrap();
            fs::hard_link(out, p).unwrap();
            "replaced by a hard link to precious.bin".into()
        });
        eprintln!(
            "RECYCLE SWAP HARDLINK: recycled {:?}; problems {:?}",
            r.recycled, r.problems
        );
        assert_eq!(r.recycled.files, 0);
        assert_eq!(r.problems.len(), 1);
        assert!(r.problems[0].contains("hard link"), "{:?}", r.problems);
        assert!(lo.join("target.bin").exists());
        assert_eq!(fs::read(&outside).unwrap(), vec![7u8; 40]);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_whole_folder_modified_before_recycle_is_left() {
        let (base, dirs, roaming) = leftover_setup("rdir-swap");
        let lo = roaming.join("Qzxvwkjm");
        write(&lo.join("a.bin"), 30);
        let outside = base.join("precious.bin");
        fs::write(&outside, vec![8u8; 40]).unwrap();
        settle();
        let f = leftover(&lo, vec![]);
        let lo_clone = lo.clone();
        let out_clone = outside.clone();
        let mut once = false;
        set_hook(move |stage, _, shown| {
            if stage == "before recycle" && shown == "Qzxvwkjm" && !once {
                once = true;
                fs::hard_link(&out_clone, lo_clone.join("sneaky.bin")).unwrap();
            }
        });
        let r = clean(&f, &dirs, &base).unwrap();
        clear_faults();
        eprintln!(
            "RECYCLE DIR SWAP: recycled {:?}; problems {:?}; still there: {}",
            r.recycled,
            r.problems,
            lo.exists()
        );
        assert_eq!(r.recycled.files, 0);
        assert_eq!(r.problems.len(), 1);
        assert!(r.problems[0].contains("hard link"), "{:?}", r.problems);
        assert!(lo.join("a.bin").exists());
        assert!(lo.join("sneaky.bin").exists());
        assert_eq!(fs::read(&outside).unwrap(), vec![8u8; 40]);
        fs::remove_dir_all(&base).unwrap();
    }

    mod link_redirection_tests {
        use super::*;

        #[test]
        fn whole_folder_swapped_for_link_before_pin_is_refused() {
            let (base, dirs, roaming) = leftover_setup("whole-before-pin");
            let lo = roaming.join("QzxBeforePin");
            write(&lo.join("a.bin"), 40);
            settle();
            let f = leftover(&lo, vec![]);
            assert!(recycles_whole(&f));

            let moved = base.join("elsewhere").join("QzxBeforePin");
            let (a, b) = (lo.clone(), moved.clone());
            let mut once = false;
            set_hook(move |stage, dir, _| {
                if stage == "before pin" && dir == a && !once {
                    once = true;
                    redirect(&a, &b);
                }
            });
            let r = clean(&f, &dirs, &base);
            clear_faults();

            let survived = moved.join("a.bin").exists();
            eprintln!(
                "WHOLE BEFORE PIN: {}; target survived: {survived}",
                outcome(&r)
            );
            unlink(&lo);
            assert!(
                matches!(r, Err(Refused::Linked(_))),
                "expected Refused::Linked, got {}",
                outcome(&r)
            );
            assert!(survived, "outside target must survive");
            assert_eq!(fs::read(moved.join("a.bin")).unwrap(), vec![7u8; 40]);
            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn whole_folder_swapped_for_link_before_recycle_is_left() {
            let (base, dirs, roaming) = leftover_setup("whole-before-recycle-swap");
            let lo = roaming.join("QzxBeforeRecycleSwap");
            write(&lo.join("a.bin"), 40);
            settle();
            let f = leftover(&lo, vec![]);
            assert!(recycles_whole(&f));

            let moved = base.join("elsewhere").join("QzxBeforeRecycleSwap");
            let (a, b) = (lo.clone(), moved.clone());
            let mut once = false;
            set_hook(move |stage, _, shown| {
                if stage == "before recycle" && shown == "QzxBeforeRecycleSwap" && !once {
                    once = true;
                    redirect(&a, &b);
                }
            });
            let r = clean(&f, &dirs, &base).unwrap();
            clear_faults();

            let survived = moved.join("a.bin").exists();
            eprintln!(
                "WHOLE BEFORE RECYCLE SWAP: recycled {:?}; changed {:?}; problems {}; target survived: {survived}",
                r.recycled,
                r.changed,
                rel_text(&format!("{:?}", r.problems))
            );
            unlink(&lo);
            assert_eq!(r.recycled.files, 0);
            assert!(!r.changed.is_empty(), "expected changed receipt entry");
            assert!(survived, "outside target must survive");
            assert_eq!(fs::read(moved.join("a.bin")).unwrap(), vec![7u8; 40]);
            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn whole_folder_with_inner_link_planted_before_recycle_is_left() {
            let (base, dirs, roaming) = leftover_setup("whole-before-recycle-inner");
            let lo = roaming.join("QzxBeforeRecycleInner");
            write(&lo.join("a.bin"), 40);
            settle();
            let f = leftover(&lo, vec![]);
            assert!(recycles_whole(&f));

            let outside = base.join("elsewhere").join("secret");
            let lo_clone = lo.clone();
            let out_clone = outside.clone();
            let mut once = false;
            set_hook(move |stage, _, shown| {
                if stage == "before recycle" && shown == "QzxBeforeRecycleInner" && !once {
                    once = true;
                    let inner = lo_clone.join("sneaky");
                    write(&inner.join("precious.txt"), 25);
                    redirect(&inner, &out_clone);
                }
            });
            let r = clean(&f, &dirs, &base).unwrap();
            clear_faults();

            let original_survived = lo.join("a.bin").exists();
            let outside_survived = outside.join("precious.txt").exists();
            eprintln!(
                "WHOLE BEFORE RECYCLE INNER LINK: recycled {:?}; changed {:?}; problems {}; original={original_survived}; outside={outside_survived}",
                r.recycled,
                r.changed,
                rel_text(&format!("{:?}", r.problems))
            );
            unlink(&lo.join("sneaky"));
            assert_eq!(r.recycled.files, 0);
            assert!(!r.changed.is_empty(), "expected changed receipt entry");
            assert!(original_survived, "original file must remain");
            assert_eq!(fs::read(lo.join("a.bin")).unwrap(), vec![7u8; 40]);
            assert!(outside_survived, "outside target must survive");
            assert_eq!(
                fs::read(outside.join("precious.txt")).unwrap(),
                vec![7u8; 25]
            );
            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn user_temp_subfolder_with_hard_link_is_left() {
            let (base, mut dirs, _) = leftover_setup("temp-hardlink");
            let temp = base.join("Temp");
            dirs.temp = Some(temp.clone());
            let outside = base.join("precious.bin");
            fs::write(&outside, vec![9u8; 60]).unwrap();
            fs::create_dir_all(temp.join("olddir")).unwrap();
            fs::hard_link(&outside, temp.join("olddir").join("linked.tmp")).unwrap();
            write(&temp.join("olddir").join("normal.tmp"), 40);
            make_old(&temp.join("olddir").join("linked.tmp"));
            make_old(&temp.join("olddir").join("normal.tmp"));
            let ages_settable =
                cfg!(windows) || !birth_known(&temp.join("olddir").join("normal.tmp"));
            settle();

            let mut f = finding(vec![temp.clone()], "user-temp");
            if ages_settable {
                scan(&mut f);
            } else {
                f.measured_at = now_unix();
                f.bytes = 100;
                f.files = 2;
            }
            let r = if ages_settable {
                clean(&f, &dirs, &base).unwrap()
            } else {
                let log = Mutex::new(Log::default());
                let cancel = AtomicBool::new(false);
                let mut run = Run {
                    f: &f,
                    r: Receipt {
                        measured: f.bytes,
                        ..Default::default()
                    },
                    budget: f.reclaimable(),
                    cutoff: f.measured_at,
                    log: &log,
                    cancel: &cancel,
                    at: temp.clone(),
                    busy: Vec::new(),
                    recycler: None,
                };
                run.recycle();
                run.r
            };

            eprintln!(
                "TEMP HARDLINK: ages_settable={ages_settable}; recycled {:?}; problems {}",
                r.recycled,
                rel_text(&format!("{:?}", r.problems))
            );
            assert_eq!((r.recycled.files, r.recycled.bytes), (1, 40));
            assert_eq!(
                r.problems.len(),
                1,
                "{}",
                rel_text(&format!("{:?}", r.problems))
            );
            assert!(
                r.problems[0].contains("linked.tmp") && r.problems[0].contains("hard link"),
                "{}",
                rel_text(&format!("{:?}", r.problems))
            );
            assert!(temp.join("olddir").join("linked.tmp").exists());
            assert!(!temp.join("olddir").join("normal.tmp").exists());
            assert_eq!(fs::read(&outside).unwrap(), vec![9u8; 60]);
            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn delete_tree_skips_static_file_symlink_and_leaves_hard_link() {
            let (base, dirs, _) = setup("d3d-static-links");
            let cache = dirs.local_appdata.as_ref().unwrap().join("D3DSCache");
            let sub = cache.join("game");
            write(&sub.join("regular.bin"), 80);

            let outside_sym = base.join("outside_sym.bin");
            fs::write(&outside_sym, vec![3u8; 50]).unwrap();
            let outside_hl = base.join("outside_hl.bin");
            fs::write(&outside_hl, vec![5u8; 64]).unwrap();

            fs::hard_link(&outside_hl, sub.join("hardlinked.bin")).unwrap();
            let sym_path = sub.join("symlinked.bin");
            #[cfg(unix)]
            let sym_made = {
                std::os::unix::fs::symlink(&outside_sym, &sym_path).unwrap();
                true
            };
            #[cfg(windows)]
            let sym_made = std::os::windows::fs::symlink_file(&outside_sym, &sym_path).is_ok();

            settle();
            let mut f = finding(vec![cache.clone()], "d3d-shaders");
            scan(&mut f);
            let r = clean(&f, &dirs, &base).unwrap();
            let after = tree(&cache);

            eprintln!(
                "D3D STATIC LINKS: sym_made={sym_made}; deleted {:?}; problems {}; after {after:?}",
                r.deleted,
                rel_text(&format!("{:?}", r.problems))
            );
            assert_eq!(f.action, Action::DeleteNow);
            assert_eq!((r.deleted.files, r.deleted.bytes), (1, 80));
            assert!(r.recycled.is_empty());
            assert_eq!(
                r.problems.len(),
                1,
                "{}",
                rel_text(&format!("{:?}", r.problems))
            );
            assert!(
                r.problems[0].contains(&sep("game/hardlinked.bin"))
                    && r.problems[0].contains("hard link"),
                "{}",
                rel_text(&format!("{:?}", r.problems))
            );
            let mut expected = vec![("game/".into(), 0), ("game/hardlinked.bin".into(), 64)];
            if sym_made {
                expected.push(("game/symlinked.bin@".into(), 0));
            }
            assert_eq!(after, expected);
            assert_eq!(fs::read(&outside_sym).unwrap(), vec![3u8; 50]);
            assert_eq!(fs::read(&outside_hl).unwrap(), vec![5u8; 64]);
            fs::remove_dir_all(&base).unwrap();
        }
    }

    #[test]
    fn recycles_whole_requires_leftover_without_personal_or_excluded_paths() {
        let root = PathBuf::from("QzxWholeCheck");
        let mut f = finding(vec![root.clone()], "leftover");
        assert!(recycles_whole(&f));

        f.exclude.push(root.join("Cache"));
        assert!(!recycles_whole(&f));

        f.exclude.clear();
        f.personal.push(crate::model::PersonalData {
            label: "Saved progress".into(),
            path: root.join("Saves"),
            bytes: 40,
        });
        assert!(!recycles_whole(&f));

        f.personal.clear();
        assert!(recycles_whole(&f));

        f.rule = Some("crash-dumps");
        assert!(!recycles_whole(&f));

        f.rule = None;
        assert!(!recycles_whole(&f));
    }

    #[test]
    fn recycles_around_excluded_nested_dir_and_file_in_a_leftover() {
        let (base, dirs, roaming) = leftover_setup("lo-exclude");
        let lo = roaming.join("QzxExclude");
        write(&lo.join("nested").join("cache").join("c.bin"), 40);
        write(&lo.join("nested").join("trash.tmp"), 25);
        write(&lo.join("nested").join("old_sub").join("x.bin"), 35);
        write(&lo.join("keep.ini"), 15);
        write(&lo.join("top.log"), 20);
        write(&lo.join("junk").join("j.bin"), 60);
        settle();
        let mut f = leftover(&lo, vec![]);
        f.exclude = vec![lo.join("nested").join("cache"), lo.join("keep.ini")];
        assert!(!recycles_whole(&f));
        let r = clean(&f, &dirs, &base).unwrap();
        let after = tree(&lo);
        eprintln!(
            "LEFTOVER EXCLUDE: recycled {:?}; kept {:?}; problems {}; after {after:?}",
            r.recycled,
            r.kept,
            rel_text(&format!("{:?}", r.problems))
        );
        assert!(lo.exists(), "root folder must not be recycled whole");
        assert_eq!(
            (r.recycled.count, r.recycled.files, r.recycled.bytes),
            (4, 4, 140)
        );
        assert!(r.recycled.has("top.log"));
        assert!(r.recycled.has("junk"));
        assert!(r.recycled.has(&sep("nested/trash.tmp")));
        assert!(r.recycled.has(&sep("nested/old_sub")));
        assert!(r.kept.is_empty(), "excluded paths should stay silently");
        assert!(r.problems.is_empty(), "{}", rel_text(&format!("{r:?}")));
        assert_eq!(
            after,
            vec![
                ("keep.ini".into(), 15),
                ("nested/".into(), 0),
                ("nested/cache/".into(), 0),
                ("nested/cache/c.bin".into(), 40),
            ]
        );
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn recycles_prefix_similar_siblings_around_personal_and_excluded_paths() {
        let (base, dirs, roaming) = leftover_setup("lo-prefix-siblings");
        let lo = roaming.join("QzxPrefixSiblings");
        write(&lo.join("Saves").join("slot1.sav"), 40);
        write(&lo.join("Saves2").join("old.sav"), 50);
        write(&lo.join("Cache").join("c.bin"), 30);
        write(&lo.join("Cache2").join("stale.bin"), 70);
        write(&lo.join("keep.dat"), 15);
        write(&lo.join("keep.dat.bak"), 25);
        settle();
        let saves = crate::model::PersonalData {
            label: "Saved progress".into(),
            path: lo.join("Saves"),
            bytes: 40,
        };
        let mut f = leftover(&lo, vec![saves]);
        f.exclude = vec![lo.join("Cache"), lo.join("keep.dat")];
        let r = clean(&f, &dirs, &base).unwrap();
        let after = tree(&lo);
        eprintln!(
            "LEFTOVER PREFIX SIBLINGS: recycled {:?}; kept {:?}; problems {}; after {after:?}",
            r.recycled,
            r.kept,
            rel_text(&format!("{:?}", r.problems))
        );
        assert!(lo.exists());
        assert_eq!(
            (r.recycled.count, r.recycled.files, r.recycled.bytes),
            (3, 3, 145)
        );
        assert!(r.recycled.has("Saves2"));
        assert!(r.recycled.has("Cache2"));
        assert!(r.recycled.has("keep.dat.bak"));
        assert_eq!((r.kept.count, r.kept.bytes), (1, 40));
        assert_eq!(r.kept.names, vec![("Saves".to_string(), 40)]);
        assert!(r.problems.is_empty(), "{}", rel_text(&format!("{r:?}")));
        assert_eq!(
            after,
            vec![
                ("Cache/".into(), 0),
                ("Cache/c.bin".into(), 30),
                ("Saves/".into(), 0),
                ("Saves/slot1.sav".into(), 40),
                ("keep.dat".into(), 15),
            ]
        );
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn recycles_around_excluded_paths_for_non_leftover_rule() {
        let (base, dirs, _) = leftover_setup("rule-exclude");
        let dumps = dirs.local_appdata.as_ref().unwrap().join("CrashDumps");
        write(&dumps.join("keep_sub").join("nested.dmp"), 35);
        write(&dumps.join("keep.dmp"), 20);
        write(&dumps.join("old.dmp"), 50);
        write(&dumps.join("stale_dir").join("a.dmp"), 80);
        settle();
        let mut f = finding(vec![dumps.clone()], "crash-dumps");
        scan(&mut f);
        f.exclude = vec![dumps.join("keep_sub"), dumps.join("keep.dmp")];
        assert_eq!(f.action, Action::Recycle);
        assert_eq!(f.scope.min_age_days, 0);
        let r = clean(&f, &dirs, &base).unwrap();
        let after = tree(&dumps);
        eprintln!(
            "RULE EXCLUDE: recycled {:?}; kept {:?}; problems {}; after {after:?}",
            r.recycled,
            r.kept,
            rel_text(&format!("{:?}", r.problems))
        );
        assert!(dumps.exists(), "rule root folder must stay on disk");
        assert_eq!(
            (r.recycled.count, r.recycled.files, r.recycled.bytes),
            (2, 2, 130)
        );
        assert!(r.recycled.has("old.dmp"));
        assert!(r.recycled.has("stale_dir"));
        assert!(r.kept.is_empty());
        assert!(r.problems.is_empty(), "{}", rel_text(&format!("{r:?}")));
        assert_eq!(
            after,
            vec![
                ("keep.dmp".into(), 20),
                ("keep_sub/".into(), 0),
                ("keep_sub/nested.dmp".into(), 35),
            ]
        );
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn recycles_around_case_variant_excluded_paths() {
        let (base, dirs, roaming) = leftover_setup("lo-case-exclude");
        let lo = roaming.join("QzxCaseExclude");
        write(&lo.join("Nested").join("KeepCache").join("c.bin"), 40);
        write(&lo.join("Nested").join("drop.bin"), 25);
        write(&lo.join("KeepFile.DAT"), 15);
        write(&lo.join("other.bin"), 50);
        settle();
        let mut f = leftover(&lo, vec![]);
        f.exclude = vec![lo.join("nested").join("keepcache"), lo.join("KEEPFILE.DAT")];
        let r = clean(&f, &dirs, &base).unwrap();
        let after = tree(&lo);
        eprintln!(
            "CASE EXCLUDE: recycled {:?}; kept {:?}; problems {}; after {after:?}",
            r.recycled,
            r.kept,
            rel_text(&format!("{:?}", r.problems))
        );
        assert!(lo.exists());
        assert_eq!(
            (r.recycled.count, r.recycled.files, r.recycled.bytes),
            (2, 2, 75)
        );
        assert!(r.recycled.has(&sep("Nested/drop.bin")));
        assert!(r.recycled.has("other.bin"));
        assert!(r.kept.is_empty());
        assert!(r.problems.is_empty(), "{}", rel_text(&format!("{r:?}")));
        assert_eq!(
            after,
            vec![
                ("KeepFile.DAT".into(), 15),
                ("Nested/".into(), 0),
                ("Nested/KeepCache/".into(), 0),
                ("Nested/KeepCache/c.bin".into(), 40),
            ]
        );
        fs::remove_dir_all(&base).unwrap();
    }

    // ---- End-to-end authorization boundary tests ----

    fn assert_log_empty(log: &Mutex<Log>) {
        let g = log.lock().unwrap();
        assert!(
            g.deleted.is_empty(),
            "expected empty deleted log, got {:?}",
            g.deleted
        );
        assert!(
            g.recycled.is_empty(),
            "expected empty recycled log, got {:?}",
            g.recycled
        );
    }

    fn chromium_findings_for(dirs: &KnownDirs) -> Vec<Finding> {
        rules::find_chromium_caches(dirs)
            .into_iter()
            .map(|c| {
                let mut f = finding(
                    c.dirs,
                    if c.known {
                        "chromium"
                    } else {
                        "chromium-layout"
                    },
                );
                f.app = c.app;
                if !c.known {
                    f.confidence = Confidence::Possible;
                }
                scan(&mut f);
                f
            })
            .collect()
    }

    #[test]
    fn refuses_multi_path_findings_atomically_for_pattern_and_chromium_rules() {
        let (base, dirs, ex) = setup("auth-multipath");
        let local = dirs.local_appdata.as_ref().unwrap().clone();

        // Pattern rule (thumbnails) fixture: valid folder + outside folder.
        let thumb_file = ex.join("thumbcache_32.db");
        write(&thumb_file, 128);
        let outside = base.join("outside");
        let outside_thumb = outside.join("thumbcache_32.db");
        let outside_cache = outside.join("c.bin");
        write(&outside_thumb, 64);
        write(&outside_cache, 64);

        // Chromium rule fixture (Brave): valid cache dir + outside folder.
        let brave_profile = local
            .join("BraveSoftware")
            .join("Brave-Browser")
            .join("User Data")
            .join("Default");
        let brave_gpu_file = brave_profile.join("GPUCache").join("g.bin");
        let brave_cache_file = brave_profile.join("Cache").join("c.bin");
        write(&brave_gpu_file, 40);
        write(&brave_cache_file, 60);

        settle();

        // Pattern rule: [valid, outside] and [outside, valid] via both clean() and CleanBatch::clean_logged().
        let cancel = AtomicBool::new(false);
        let mut batch = CleanBatch::new();
        for paths in [
            vec![ex.clone(), outside.clone()],
            vec![outside.clone(), ex.clone()],
        ] {
            let mut f = finding(paths, "thumbnails");
            scan(&mut f);
            assert!(f.bytes > 0);
            assert_eq!(
                clean(&f, &dirs, &base).unwrap_err(),
                Refused::FolderChanged(outside.clone())
            );

            let log = Mutex::new(Log::default());
            assert_eq!(
                batch
                    .clean_logged(&f, &dirs, &base, &log, &cancel)
                    .unwrap_err(),
                Refused::FolderChanged(outside.clone())
            );
            assert_log_empty(&log);
            assert!(thumb_file.exists(), "valid pattern folder must stay intact");
            assert!(outside_thumb.exists(), "outside folder must stay intact");
        }

        // Chromium rule: [valid, outside] and [outside, valid] via both clean() and CleanBatch::clean_logged().
        let brave = chromium_findings_for(&dirs)
            .into_iter()
            .find(|f| f.rule == Some("chromium") && f.app == "Brave")
            .expect("expected Brave chromium finding");
        let valid_brave_dir = brave.paths[0].clone();
        for paths in [
            vec![valid_brave_dir.clone(), outside.clone()],
            vec![outside.clone(), valid_brave_dir.clone()],
        ] {
            let mut f = brave.clone();
            f.paths = paths;
            scan(&mut f);
            assert!(f.bytes > 0);
            assert_eq!(
                clean(&f, &dirs, &base).unwrap_err(),
                Refused::FolderChanged(outside.clone())
            );

            let log = Mutex::new(Log::default());
            assert_eq!(
                batch
                    .clean_logged(&f, &dirs, &base, &log, &cancel)
                    .unwrap_err(),
                Refused::FolderChanged(outside.clone())
            );
            assert_log_empty(&log);
            assert!(brave_gpu_file.exists(), "Brave GPUCache must stay intact");
            assert!(brave_cache_file.exists(), "Brave Cache must stay intact");
            assert!(outside_cache.exists(), "outside folder must stay intact");
        }

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn refuses_cross_app_and_cross_rule_chromium_findings() {
        let (base, dirs, roaming) = leftover_setup("auth-chromium-cross");
        let local = dirs.local_appdata.as_ref().unwrap().clone();

        let brave_profile = local
            .join("BraveSoftware")
            .join("Brave-Browser")
            .join("User Data")
            .join("Default");
        let brave_gpu = brave_profile.join("GPUCache").join("g.bin");
        let brave_cache = brave_profile.join("Cache").join("c.bin");
        write(&brave_gpu, 40);
        write(&brave_cache, 60);

        let vivaldi_profile = local.join("Vivaldi").join("User Data").join("Default");
        let vivaldi_gpu = vivaldi_profile.join("GPUCache").join("g.bin");
        let vivaldi_code = vivaldi_profile.join("Code Cache").join("c.bin");
        write(&vivaldi_gpu, 30);
        write(&vivaldi_code, 50);

        let custom_profile = roaming.join("QzxElectronApp");
        let custom_gpu = custom_profile.join("GPUCache").join("g.bin");
        let custom_cache = custom_profile.join("Cache").join("c.bin");
        write(&custom_gpu, 25);
        write(&custom_cache, 35);

        settle();

        let findings = chromium_findings_for(&dirs);
        assert_eq!(
            findings.len(),
            3,
            "expected Brave, Vivaldi, and custom Chromium findings"
        );
        let brave = findings
            .iter()
            .find(|f| f.rule == Some("chromium") && f.app == "Brave")
            .unwrap()
            .clone();
        let vivaldi = findings
            .iter()
            .find(|f| f.rule == Some("chromium") && f.app == "Vivaldi")
            .unwrap()
            .clone();
        let custom = findings
            .iter()
            .find(|f| f.rule == Some("chromium-layout"))
            .unwrap()
            .clone();

        let cancel = AtomicBool::new(false);
        let mut batch = CleanBatch::new();

        // Mixing Brave and Vivaldi cache paths in either order.
        let brave_dir = brave.paths[0].clone();
        let vivaldi_dir = vivaldi.paths[0].clone();
        for paths in [
            vec![brave_dir.clone(), vivaldi_dir.clone()],
            vec![vivaldi_dir.clone(), brave_dir.clone()],
        ] {
            let mut mixed = brave.clone();
            mixed.paths = paths;
            scan(&mut mixed);
            let log = Mutex::new(Log::default());
            assert_eq!(
                batch
                    .clean_logged(&mixed, &dirs, &base, &log, &cancel)
                    .unwrap_err(),
                Refused::FolderChanged(vivaldi_dir.clone())
            );
            assert_log_empty(&log);
        }

        // Vivaldi finding poisoned with a Brave cache path.
        let mut vivaldi_mixed = vivaldi.clone();
        vivaldi_mixed.paths = vec![vivaldi_dir.clone(), brave_dir.clone()];
        scan(&mut vivaldi_mixed);
        assert_eq!(
            clean(&vivaldi_mixed, &dirs, &base).unwrap_err(),
            Refused::FolderChanged(brave_dir.clone())
        );

        // Swapping rule IDs between `chromium` and `chromium-layout` (with matching rule action).
        let mut brave_as_layout = brave.clone();
        brave_as_layout.rule = Some("chromium-layout");
        brave_as_layout.action = Action::Recycle;
        assert!(matches!(
            clean(&brave_as_layout, &dirs, &base),
            Err(Refused::FolderChanged(_))
        ));

        let mut custom_as_known = custom.clone();
        custom_as_known.rule = Some("chromium");
        custom_as_known.action = Action::DeleteNow;
        assert!(matches!(
            clean(&custom_as_known, &dirs, &base),
            Err(Refused::FolderChanged(_))
        ));

        // Changing `f.app` on known and layout-only Chromium findings.
        let mut brave_wrong_known_app = brave.clone();
        brave_wrong_known_app.app = "Vivaldi".into();
        assert!(matches!(
            clean(&brave_wrong_known_app, &dirs, &base),
            Err(Refused::FolderChanged(_))
        ));

        let mut brave_unknown_app = brave.clone();
        brave_unknown_app.app = "NotABrowser".into();
        assert!(matches!(
            clean(&brave_unknown_app, &dirs, &base),
            Err(Refused::FolderChanged(_))
        ));

        let mut custom_wrong_app = custom.clone();
        custom_wrong_app.app = "OtherElectronApp".into();
        assert!(matches!(
            clean(&custom_wrong_app, &dirs, &base),
            Err(Refused::FolderChanged(_))
        ));

        // Confirm zero deletions or recycles across all three apps.
        for p in [
            &brave_gpu,
            &brave_cache,
            &vivaldi_gpu,
            &vivaldi_code,
            &custom_gpu,
            &custom_cache,
        ] {
            assert!(p.exists(), "expected file to remain intact after refusal");
        }
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn refuses_forged_action_scope_and_empty_paths() {
        let (base, mut dirs, roaming) = leftover_setup("auth-forge");
        let local = dirs.local_appdata.as_ref().unwrap().clone();
        let ex = local.join("Microsoft").join("Windows").join("Explorer");
        let temp = base.join("Temp");
        fs::create_dir_all(&temp).unwrap();
        dirs.temp = Some(temp.clone());

        let thumb_file = ex.join("thumbcache_32.db");
        write(&thumb_file, 100);
        let old_tmp = temp.join("old.tmp");
        write(&old_tmp, 120);
        make_old(&old_tmp);

        let lo = roaming.join("QzxForgeLeftover");
        let lo_file = lo.join("data.bin");
        write(&lo_file, 80);

        let custom_profile = roaming.join("QzxForgeElectron");
        let custom_gpu = custom_profile.join("GPUCache").join("g.bin");
        let custom_cache = custom_profile.join("Cache").join("c.bin");
        write(&custom_gpu, 30);
        write(&custom_cache, 40);

        settle();

        let cancel = AtomicBool::new(false);
        let mut batch = CleanBatch::new();

        // Forge Action::DeleteNow on recycle-only `leftover`.
        let mut lo_forged = leftover(&lo, vec![]);
        lo_forged.action = Action::DeleteNow;
        let log = Mutex::new(Log::default());
        assert_eq!(
            batch
                .clean_logged(&lo_forged, &dirs, &base, &log, &cancel)
                .unwrap_err(),
            Refused::NotCleanable
        );
        assert_log_empty(&log);
        assert!(lo_file.exists());

        // Forge Action::DeleteNow on recycle-only `chromium-layout`.
        let mut layout_forged = chromium_findings_for(&dirs)
            .into_iter()
            .find(|f| f.rule == Some("chromium-layout"))
            .expect("expected chromium-layout finding");
        layout_forged.action = Action::DeleteNow;
        let log = Mutex::new(Log::default());
        assert_eq!(
            batch
                .clean_logged(&layout_forged, &dirs, &base, &log, &cancel)
                .unwrap_err(),
            Refused::NotCleanable
        );
        assert_log_empty(&log);
        assert!(custom_gpu.exists() && custom_cache.exists());

        // Forge Action::Recycle on DeleteNow `thumbnails`.
        let mut thumb_forged_action = scanned(vec![ex.clone()]);
        thumb_forged_action.action = Action::Recycle;
        assert_eq!(
            clean(&thumb_forged_action, &dirs, &base).unwrap_err(),
            Refused::NotCleanable
        );
        assert!(thumb_file.exists());

        // Alter f.scope.min_age_days on both `thumbnails` (0 -> 7) and `user-temp` (7 -> 0).
        let mut thumb_forged_age = scanned(vec![ex.clone()]);
        thumb_forged_age.scope.min_age_days = 7;
        assert_eq!(
            clean(&thumb_forged_age, &dirs, &base).unwrap_err(),
            Refused::NotCleanable
        );
        assert!(thumb_file.exists());

        let mut temp_forged_age = finding(vec![temp.clone()], "user-temp");
        scan(&mut temp_forged_age);
        temp_forged_age.scope.min_age_days = 0;
        assert_eq!(
            clean(&temp_forged_age, &dirs, &base).unwrap_err(),
            Refused::NotCleanable
        );
        assert!(old_tmp.exists());

        // Empty f.paths vector on pattern, chromium-layout, and leftover rules.
        let mut empty_thumb = scanned(vec![ex.clone()]);
        empty_thumb.paths.clear();
        assert_eq!(
            clean(&empty_thumb, &dirs, &base).unwrap_err(),
            Refused::NotCleanable
        );

        let mut empty_layout = chromium_findings_for(&dirs)
            .into_iter()
            .find(|f| f.rule == Some("chromium-layout"))
            .unwrap();
        empty_layout.paths.clear();
        assert_eq!(
            clean(&empty_layout, &dirs, &base).unwrap_err(),
            Refused::NotCleanable
        );

        let mut empty_lo = leftover(&lo, vec![]);
        empty_lo.paths.clear();
        assert_eq!(
            clean(&empty_lo, &dirs, &base).unwrap_err(),
            Refused::NotCleanable
        );

        // Confirm zero filesystem changes across all fixtures.
        assert!(thumb_file.exists());
        assert!(old_tmp.exists());
        assert!(lo_file.exists());
        assert!(custom_gpu.exists() && custom_cache.exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn refuses_leftover_arity_group_and_non_candidate_violations() {
        let (base, dirs, roaming) = leftover_setup("auth-leftover-bounds");
        let lo1 = roaming.join("QzxLeftoverOne");
        let lo2 = roaming.join("QzxLeftoverTwo");
        let short_lo = roaming.join("Ab");
        let outside = base.join("NotARoamingLeftover");

        write(&lo1.join("a.bin"), 70);
        write(&lo2.join("b.bin"), 90);
        write(&short_lo.join("s.bin"), 20);
        write(&outside.join("o.bin"), 30);
        settle();

        let cancel = AtomicBool::new(false);
        let mut batch = CleanBatch::new();

        // Two valid leftover folders (f.paths.len() == 2) must be refused as NotCleanable.
        let mut two_paths = leftover(&lo1, vec![]);
        two_paths.paths.push(lo2.clone());
        scan(&mut two_paths);
        let log = Mutex::new(Log::default());
        assert_eq!(
            batch
                .clean_logged(&two_paths, &dirs, &base, &log, &cancel)
                .unwrap_err(),
            Refused::NotCleanable
        );
        assert_log_empty(&log);
        assert_eq!(
            clean(&two_paths, &dirs, &base).unwrap_err(),
            Refused::NotCleanable
        );

        // Non-Group::Leftovers group on the `leftover` rule must be refused as NotCleanable.
        let mut wrong_group = leftover(&lo1, vec![]);
        wrong_group.group = Group::CachesTemp;
        assert_eq!(
            clean(&wrong_group, &dirs, &base).unwrap_err(),
            Refused::NotCleanable
        );

        // Path outside candidate roots and short (< 3 squashed chars) folder name must be refused as FolderChanged.
        let outside_lo = leftover(&outside, vec![]);
        assert_eq!(
            clean(&outside_lo, &dirs, &base).unwrap_err(),
            Refused::FolderChanged(outside.clone())
        );

        let short_finding = leftover(&short_lo, vec![]);
        assert_eq!(
            clean(&short_finding, &dirs, &base).unwrap_err(),
            Refused::FolderChanged(short_lo.clone())
        );

        // Confirm all folders and files remain completely intact.
        assert!(lo1.join("a.bin").exists());
        assert!(lo2.join("b.bin").exists());
        assert!(short_lo.join("s.bin").exists());
        assert!(outside.join("o.bin").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn batch_isolates_refused_poisoned_finding_from_subsequent_valid_findings() {
        let (base, dirs, roaming) = leftover_setup("auth-batch-iso");
        let local = dirs.local_appdata.as_ref().unwrap().clone();

        // Brave (will be poisoned) and Vivaldi (will remain valid).
        let brave_profile = local
            .join("BraveSoftware")
            .join("Brave-Browser")
            .join("User Data")
            .join("Default");
        let brave_gpu = brave_profile.join("GPUCache").join("g.bin");
        let brave_cache = brave_profile.join("Cache").join("c.bin");
        write(&brave_gpu, 40);
        write(&brave_cache, 60);

        let vivaldi_profile = local.join("Vivaldi").join("User Data").join("Default");
        let vivaldi_gpu = vivaldi_profile.join("GPUCache").join("g.bin");
        let vivaldi_code = vivaldi_profile.join("Code Cache").join("c.bin");
        write(&vivaldi_gpu, 30);
        write(&vivaldi_code, 50);

        // Outside folder used to poison Brave.
        let outside = base.join("outside");
        let outside_file = outside.join("keep.bin");
        write(&outside_file, 25);

        // Two leftover folders for a poisoned multi-path leftover, plus one valid leftover.
        let lo_poison_a = roaming.join("QzxIsoPoisonA");
        let lo_poison_b = roaming.join("QzxIsoPoisonB");
        let lo_valid = roaming.join("QzxIsoValid");
        write(&lo_poison_a.join("a.bin"), 45);
        write(&lo_poison_b.join("b.bin"), 55);
        write(&lo_valid.join("v.bin"), 85);

        settle();

        let findings = chromium_findings_for(&dirs);
        let mut brave_poisoned = findings
            .iter()
            .find(|f| f.rule == Some("chromium") && f.app == "Brave")
            .unwrap()
            .clone();
        brave_poisoned.paths.push(outside.clone());
        scan(&mut brave_poisoned);

        let vivaldi_valid = findings
            .iter()
            .find(|f| f.rule == Some("chromium") && f.app == "Vivaldi")
            .unwrap()
            .clone();

        let mut lo_poisoned = leftover(&lo_poison_a, vec![]);
        lo_poisoned.paths.push(lo_poison_b.clone());
        scan(&mut lo_poisoned);
        let lo_valid_finding = leftover(&lo_valid, vec![]);

        let cancel = AtomicBool::new(false);
        let mut batch = CleanBatch::new();

        // 1. Poisoned Brave finding is refused with an empty log.
        let log1 = Mutex::new(Log::default());
        assert_eq!(
            batch
                .clean_logged(&brave_poisoned, &dirs, &base, &log1, &cancel)
                .unwrap_err(),
            Refused::FolderChanged(outside.clone())
        );
        assert_log_empty(&log1);

        // 2. Poisoned multi-path leftover finding is refused with an empty log.
        let log2 = Mutex::new(Log::default());
        assert_eq!(
            batch
                .clean_logged(&lo_poisoned, &dirs, &base, &log2, &cancel)
                .unwrap_err(),
            Refused::NotCleanable
        );
        assert_log_empty(&log2);

        // 3. Subsequent valid Vivaldi finding cleans normally in the same batch.
        let r_vivaldi = batch
            .clean_logged(
                &vivaldi_valid,
                &dirs,
                &base,
                &Mutex::new(Log::default()),
                &cancel,
            )
            .unwrap();
        assert!(r_vivaldi.problems.is_empty(), "{:?}", r_vivaldi.problems);
        assert_eq!(r_vivaldi.deleted.bytes, vivaldi_valid.bytes);
        assert!(!vivaldi_gpu.exists() && !vivaldi_code.exists());

        // 4. Subsequent valid leftover finding recycles normally in the same batch.
        let r_lo = batch
            .clean_logged(
                &lo_valid_finding,
                &dirs,
                &base,
                &Mutex::new(Log::default()),
                &cancel,
            )
            .unwrap();
        assert!(r_lo.problems.is_empty(), "{:?}", r_lo.problems);
        assert_eq!(r_lo.recycled.bytes, 85);
        assert!(!lo_valid.exists());

        // Poisoned findings' valid folders and outside folder remain untouched.
        assert!(brave_gpu.exists() && brave_cache.exists());
        assert!(outside_file.exists());
        assert!(lo_poison_a.join("a.bin").exists());
        assert!(lo_poison_b.join("b.bin").exists());

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn firefox_cleanup_deletes_only_cache2_and_preserves_profile_data() {
        let (base, dirs, _) = setup("ff-boundary");
        let profiles = dirs
            .local_appdata
            .as_ref()
            .unwrap()
            .join("Mozilla")
            .join("Firefox")
            .join("Profiles");
        let p1 = profiles.join("abc.default-release");
        let p2 = profiles.join("xyz.dev");

        // Cache files inside cache2 across both profiles.
        write(&p1.join("cache2").join("entries").join("entry1"), 120);
        write(&p1.join("cache2").join("index"), 30);
        write(&p2.join("cache2").join("entries").join("entry2"), 80);

        // Sibling user profile data that must survive untouched.
        let keep_files = [
            p1.join("places.sqlite"),
            p1.join("logins.json"),
            p1.join("cookies.sqlite"),
            p1.join("bookmarkbackups").join("backup.jsonlz4"),
            p2.join("places.sqlite"),
            p2.join("logins.json"),
            p2.join("cookies.sqlite"),
        ];
        for path in &keep_files {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"user-profile-data").unwrap();
        }

        settle();

        let rule = rules::by_id("firefox").unwrap();
        let mut expanded: Vec<PathBuf> = rule
            .patterns
            .iter()
            .flat_map(|p| rules::expand(p, &dirs))
            .collect();
        expanded.sort();
        assert_eq!(expanded, vec![p1.join("cache2"), p2.join("cache2")]);

        let mut f = finding(expanded, "firefox");
        scan(&mut f);
        assert_eq!((f.files, f.bytes), (3, 230));

        // A CI runner sometimes runs its own Firefox in the background, which
        // would rightly refuse this clean. The check has its own test
        // (`refuses_while_the_app_that_uses_it_runs`).
        NO_PROCESSES.with(|c| c.set(true));
        let r = clean(&f, &dirs, &base);
        clear_faults();
        let r = r.unwrap();
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert_eq!((r.deleted.files, r.deleted.bytes), (3, 230));
        assert!(!p1.join("cache2").join("entries").join("entry1").exists());
        assert!(!p1.join("cache2").join("index").exists());
        assert!(!p2.join("cache2").join("entries").join("entry2").exists());

        for path in &keep_files {
            assert_eq!(
                fs::read(path).unwrap(),
                b"user-profile-data",
                "{} must survive",
                rel(path)
            );
        }

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn firefox_refuses_forged_roots_and_symlinked_profiles_or_cache() {
        let _firefox = fake_firefox_lock();
        let (base, dirs, _) = setup("ff-refuse");
        let profiles = dirs
            .local_appdata
            .as_ref()
            .unwrap()
            .join("Mozilla")
            .join("Firefox")
            .join("Profiles");
        let real_profile = profiles.join("real.default");
        let real_cache = real_profile.join("cache2");
        write(&real_cache.join("entries").join("a"), 50);
        write(&real_profile.join("places.sqlite"), 90);
        write(&real_profile.join("logins.json"), 40);

        settle();

        // 1. Forged finding targeting a profile root or the Profiles folder is refused.
        for forged in [real_profile.clone(), profiles.clone()] {
            let mut f = finding(vec![forged.clone()], "firefox");
            scan(&mut f);
            let err = clean(&f, &dirs, &base).unwrap_err();
            assert!(
                matches!(err, Refused::FolderChanged(_)),
                "forged {}: {err:?}",
                rel(&forged)
            );
            assert!(real_cache.join("entries").join("a").exists());
            assert!(real_profile.join("places.sqlite").exists());
            assert!(real_profile.join("logins.json").exists());
        }

        // 2. Symlinked/junctioned profile directory is skipped by expand and refused by clean.
        let linked_profile = profiles.join("linked.default");
        let linked_profile_cache = linked_profile.join("cache2");
        write(&linked_profile_cache.join("entries").join("b"), 60);
        write(&linked_profile.join("cookies.sqlite"), 70);
        settle();
        let mut f_linked_profile = finding(vec![linked_profile_cache.clone()], "firefox");
        scan(&mut f_linked_profile);

        let outside_profile = base.join("elsewhere").join("linked.default");
        redirect(&linked_profile, &outside_profile);

        let expanded: Vec<PathBuf> = rules::by_id("firefox")
            .unwrap()
            .patterns
            .iter()
            .flat_map(|p| rules::expand(p, &dirs))
            .collect();
        assert!(
            !expanded.contains(&linked_profile_cache),
            "symlinked profile must be skipped by expand"
        );

        let err = clean(&f_linked_profile, &dirs, &base).unwrap_err();
        assert!(
            matches!(err, Refused::FolderChanged(_) | Refused::Linked(_)),
            "{err:?}"
        );
        assert!(outside_profile
            .join("cache2")
            .join("entries")
            .join("b")
            .exists());
        assert!(outside_profile.join("cookies.sqlite").exists());
        unlink(&linked_profile);

        // 3. Symlinked/junctioned cache2 folder inside a real profile is refused with Linked.
        let mut f_linked_cache = finding(vec![real_cache.clone()], "firefox");
        scan(&mut f_linked_cache);
        let outside_cache = base.join("elsewhere").join("cache2");
        redirect(&real_cache, &outside_cache);

        let err = clean(&f_linked_cache, &dirs, &base).unwrap_err();
        assert!(
            matches!(err, Refused::Linked(_) | Refused::FolderChanged(_)),
            "{err:?}"
        );
        assert!(outside_cache.join("entries").join("a").exists());
        assert!(real_profile.join("places.sqlite").exists());
        unlink(&real_cache);

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn store_app_caches_cleanup_deletes_only_inetcache_and_tempstate() {
        let (base, dirs, _) = setup("store-boundary");
        let packages = dirs.local_appdata.as_ref().unwrap().join("Packages");
        let pkg_a = packages.join("Contoso.AppA_12345");
        let pkg_b = packages.join("Fabrikam.AppB_67890");

        // Authorized cache files across both packages.
        write(&pkg_a.join("AC").join("INetCache").join("page.dat"), 110);
        write(
            &pkg_a
                .join("AC")
                .join("INetCache")
                .join("sub")
                .join("img.bin"),
            40,
        );
        write(&pkg_a.join("TempState").join("scratch.tmp"), 50);
        write(&pkg_b.join("AC").join("INetCache").join("feed.xml"), 75);
        write(&pkg_b.join("TempState").join("work.tmp"), 25);

        // Sibling Store app state folders that must survive untouched.
        let keep_files = [
            pkg_a.join("LocalState").join("app.db"),
            pkg_a.join("RoamingState").join("prefs.json"),
            pkg_a.join("Settings").join("settings.dat"),
            pkg_a.join("LocalCache").join("cached_state.bin"),
            pkg_a.join("AC").join("OtherAC").join("keep.dat"),
            pkg_b.join("LocalState").join("state.sqlite"),
            pkg_b.join("RoamingState").join("sync.json"),
            pkg_b.join("Settings").join("settings.dat"),
            pkg_b.join("LocalCache").join("index.bin"),
        ];
        for path in &keep_files {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"store-app-state").unwrap();
        }

        settle();

        let rule = rules::by_id("store-app-caches").unwrap();
        let mut expanded: Vec<PathBuf> = rule
            .patterns
            .iter()
            .flat_map(|p| rules::expand(p, &dirs))
            .collect();
        expanded.sort();
        let mut expected = vec![
            pkg_a.join("AC").join("INetCache"),
            pkg_a.join("TempState"),
            pkg_b.join("AC").join("INetCache"),
            pkg_b.join("TempState"),
        ];
        expected.sort();
        assert_eq!(expanded, expected);

        let mut f = finding(expanded, "store-app-caches");
        scan(&mut f);
        assert_eq!((f.files, f.bytes), (5, 300));

        let r = clean(&f, &dirs, &base).unwrap();
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert_eq!((r.deleted.files, r.deleted.bytes), (5, 300));
        assert!(!pkg_a.join("AC").join("INetCache").join("page.dat").exists());
        assert!(!pkg_a
            .join("AC")
            .join("INetCache")
            .join("sub")
            .join("img.bin")
            .exists());
        assert!(!pkg_a.join("TempState").join("scratch.tmp").exists());
        assert!(!pkg_b.join("AC").join("INetCache").join("feed.xml").exists());
        assert!(!pkg_b.join("TempState").join("work.tmp").exists());

        for path in &keep_files {
            assert_eq!(
                fs::read(path).unwrap(),
                b"store-app-state",
                "{} must survive",
                rel(path)
            );
        }

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn store_app_caches_refuses_forged_roots_and_symlinked_packages() {
        let (base, dirs, _) = setup("store-refuse");
        let packages = dirs.local_appdata.as_ref().unwrap().join("Packages");
        let pkg = packages.join("Contoso.Refuse_12345");
        let inet_cache = pkg.join("AC").join("INetCache");
        let temp_state = pkg.join("TempState");
        write(&inet_cache.join("a.dat"), 60);
        write(&temp_state.join("b.tmp"), 40);
        write(&pkg.join("LocalState").join("state.db"), 80);

        settle();

        // 1. Forged findings targeting a package root, its AC directory, or Packages fail.
        for forged in [pkg.clone(), pkg.join("AC"), packages.clone()] {
            let mut f = finding(vec![forged.clone()], "store-app-caches");
            scan(&mut f);
            let err = clean(&f, &dirs, &base).unwrap_err();
            assert!(
                matches!(err, Refused::FolderChanged(_)),
                "forged {}: {err:?}",
                rel(&forged)
            );
            assert!(inet_cache.join("a.dat").exists());
            assert!(temp_state.join("b.tmp").exists());
            assert!(pkg.join("LocalState").join("state.db").exists());
        }

        // 2. Symlinked/junctioned package directory is skipped by rules::expand and refused by clean.
        let linked_pkg = packages.join("Linked.App_99999");
        let linked_inet = linked_pkg.join("AC").join("INetCache");
        let linked_temp = linked_pkg.join("TempState");
        write(&linked_inet.join("c.dat"), 55);
        write(&linked_temp.join("d.tmp"), 35);
        write(&linked_pkg.join("LocalState").join("precious.db"), 95);
        settle();

        let mut f_inet = finding(vec![linked_inet.clone()], "store-app-caches");
        scan(&mut f_inet);
        let mut f_temp = finding(vec![linked_temp.clone()], "store-app-caches");
        scan(&mut f_temp);

        let outside_pkg = base.join("elsewhere").join("Linked.App_99999");
        redirect(&linked_pkg, &outside_pkg);

        let expanded: Vec<PathBuf> = rules::by_id("store-app-caches")
            .unwrap()
            .patterns
            .iter()
            .flat_map(|p| rules::expand(p, &dirs))
            .collect();
        assert!(
            !expanded.contains(&linked_inet),
            "symlinked package INetCache must be skipped"
        );
        assert!(
            !expanded.contains(&linked_temp),
            "symlinked package TempState must be skipped"
        );

        for f in [&f_inet, &f_temp] {
            let err = clean(f, &dirs, &base).unwrap_err();
            assert!(
                matches!(err, Refused::FolderChanged(_) | Refused::Linked(_)),
                "{err:?}"
            );
        }
        assert!(outside_pkg
            .join("AC")
            .join("INetCache")
            .join("c.dat")
            .exists());
        assert!(outside_pkg.join("TempState").join("d.tmp").exists());
        assert!(outside_pkg.join("LocalState").join("precious.db").exists());
        unlink(&linked_pkg);

        // 3. Symlinked/junctioned TempState inside a real package is refused with Linked.
        let mut f_real_temp = finding(vec![temp_state.clone()], "store-app-caches");
        scan(&mut f_real_temp);
        let outside_temp = base.join("elsewhere").join("TempState");
        redirect(&temp_state, &outside_temp);

        let err = clean(&f_real_temp, &dirs, &base).unwrap_err();
        assert!(
            matches!(err, Refused::Linked(_) | Refused::FolderChanged(_)),
            "{err:?}"
        );
        assert!(outside_temp.join("b.tmp").exists());
        unlink(&temp_state);

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn chromium_and_layout_cleanup_preserves_sibling_profile_data() {
        let (base, dirs, roaming) = leftover_setup("chromium-boundary");
        let local = dirs.local_appdata.as_ref().unwrap().clone();

        // Known Chromium app (Brave) with User Data shader caches and Default profile caches.
        let user_data = local
            .join("BraveSoftware")
            .join("Brave-Browser")
            .join("User Data");
        let default_profile = user_data.join("Default");
        write(&user_data.join("ShaderCache").join("shader.bin"), 45);
        write(&user_data.join("GrShaderCache").join("gr.bin"), 55);
        write(&default_profile.join("Cache").join("data_1"), 100);
        write(
            &default_profile.join("Code Cache").join("js").join("entry"),
            80,
        );
        write(&default_profile.join("GPUCache").join("gpu.bin"), 60);

        let brave_keep = [
            user_data.join("Local State"),
            default_profile.join("Bookmarks"),
            default_profile.join("Cookies"),
            default_profile.join("Login Data"),
            default_profile
                .join("Extensions")
                .join("ext1")
                .join("manifest.json"),
        ];
        for path in &brave_keep {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"chromium-user-data").unwrap();
        }

        // Unknown Electron app (chromium-layout -> Action::Recycle).
        let electron = roaming.join("QzxElectronBoundary");
        write(&electron.join("Cache").join("c.bin"), 35);
        write(&electron.join("Code Cache").join("cc.bin"), 45);
        write(&electron.join("GPUCache").join("g.bin"), 20);

        let electron_keep = [
            electron.join("Local State"),
            electron.join("Bookmarks"),
            electron.join("Cookies"),
            electron.join("Login Data"),
            electron
                .join("Extensions")
                .join("ext2")
                .join("manifest.json"),
        ];
        for path in &electron_keep {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"electron-user-data").unwrap();
        }

        settle();

        let caches = rules::find_chromium_caches(&dirs);
        assert_eq!(caches.len(), 2, "expected Brave and QzxElectronBoundary");

        let brave_cache = caches.iter().find(|c| c.app == "Brave" && c.known).unwrap();
        let mut f_brave = finding(brave_cache.dirs.clone(), "chromium");
        f_brave.app = brave_cache.app.clone();
        scan(&mut f_brave);
        assert_eq!((f_brave.files, f_brave.bytes), (5, 340));

        let r_brave = clean(&f_brave, &dirs, &base).unwrap();
        assert!(r_brave.problems.is_empty(), "{:?}", r_brave.problems);
        assert_eq!((r_brave.deleted.files, r_brave.deleted.bytes), (5, 340));
        assert!(!user_data.join("ShaderCache").join("shader.bin").exists());
        assert!(!user_data.join("GrShaderCache").join("gr.bin").exists());
        assert!(!default_profile.join("Cache").join("data_1").exists());
        assert!(!default_profile
            .join("Code Cache")
            .join("js")
            .join("entry")
            .exists());
        assert!(!default_profile.join("GPUCache").join("gpu.bin").exists());
        for path in &brave_keep {
            assert_eq!(
                fs::read(path).unwrap(),
                b"chromium-user-data",
                "{} must survive",
                rel(path)
            );
        }

        let electron_cache = caches
            .iter()
            .find(|c| c.app == "QzxElectronBoundary" && !c.known)
            .unwrap();
        let mut f_electron = finding(electron_cache.dirs.clone(), "chromium-layout");
        f_electron.app = electron_cache.app.clone();
        f_electron.confidence = Confidence::Possible;
        scan(&mut f_electron);
        assert_eq!((f_electron.files, f_electron.bytes), (3, 100));

        let r_electron = clean(&f_electron, &dirs, &base).unwrap();
        assert!(r_electron.problems.is_empty(), "{:?}", r_electron.problems);
        assert_eq!(
            (r_electron.recycled.files, r_electron.recycled.bytes),
            (3, 100)
        );
        assert!(!electron.join("Cache").join("c.bin").exists());
        assert!(!electron.join("Code Cache").join("cc.bin").exists());
        assert!(!electron.join("GPUCache").join("g.bin").exists());
        for path in &electron_keep {
            assert_eq!(
                fs::read(path).unwrap(),
                b"electron-user-data",
                "{} must survive",
                rel(path)
            );
        }

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn chromium_refuses_forged_roots_mismatches_and_symlinks() {
        let (base, dirs, roaming) = leftover_setup("chromium-refuse");
        let local = dirs.local_appdata.as_ref().unwrap().clone();

        let user_data = local
            .join("BraveSoftware")
            .join("Brave-Browser")
            .join("User Data");
        let default_profile = user_data.join("Default");
        let extensions = default_profile.join("Extensions");
        write(&user_data.join("ShaderCache").join("s.bin"), 40);
        write(&user_data.join("Local State"), 25);
        write(&default_profile.join("Cache").join("c.bin"), 50);
        write(&default_profile.join("GPUCache").join("g.bin"), 30);
        write(&default_profile.join("Bookmarks"), 20);
        write(&extensions.join("ext1").join("manifest.json"), 15);

        let electron = roaming.join("QzxElectronRefuse");
        write(&electron.join("Cache").join("ec.bin"), 35);
        write(&electron.join("GPUCache").join("eg.bin"), 25);
        write(&electron.join("Cookies"), 15);

        settle();

        // 1. Forged findings targeting Default, User Data, or Extensions fail with FolderChanged.
        for forged in [
            default_profile.clone(),
            user_data.clone(),
            extensions.clone(),
        ] {
            let mut f = finding(vec![forged.clone()], "chromium");
            f.app = "Brave".into();
            scan(&mut f);
            let err = clean(&f, &dirs, &base).unwrap_err();
            assert!(
                matches!(err, Refused::FolderChanged(_)),
                "forged {}: {err:?}",
                rel(&forged)
            );
        }

        // 2. Mismatched app name fails with FolderChanged.
        let brave_dirs = vec![
            default_profile.join("Cache"),
            default_profile.join("GPUCache"),
        ];
        let mut f_wrong_app = finding(brave_dirs.clone(), "chromium");
        f_wrong_app.app = "Vivaldi".into();
        scan(&mut f_wrong_app);
        assert!(matches!(
            clean(&f_wrong_app, &dirs, &base),
            Err(Refused::FolderChanged(_))
        ));

        // 3. Swapping chromium and chromium-layout rules fails with FolderChanged.
        let mut f_known_as_layout = finding(brave_dirs.clone(), "chromium-layout");
        f_known_as_layout.app = "Brave".into();
        f_known_as_layout.confidence = Confidence::Possible;
        scan(&mut f_known_as_layout);
        assert!(matches!(
            clean(&f_known_as_layout, &dirs, &base),
            Err(Refused::FolderChanged(_))
        ));

        let electron_dirs = vec![electron.join("Cache"), electron.join("GPUCache")];
        let mut f_unknown_as_known = finding(electron_dirs, "chromium");
        f_unknown_as_known.app = "QzxElectronRefuse".into();
        scan(&mut f_unknown_as_known);
        assert!(matches!(
            clean(&f_unknown_as_known, &dirs, &base),
            Err(Refused::FolderChanged(_))
        ));

        // Zero files deleted by any of the forged/mismatched attempts above.
        assert!(user_data.join("ShaderCache").join("s.bin").exists());
        assert!(user_data.join("Local State").exists());
        assert!(default_profile.join("Cache").join("c.bin").exists());
        assert!(default_profile.join("GPUCache").join("g.bin").exists());
        assert!(default_profile.join("Bookmarks").exists());
        assert!(extensions.join("ext1").join("manifest.json").exists());
        assert!(electron.join("Cache").join("ec.bin").exists());
        assert!(electron.join("GPUCache").join("eg.bin").exists());
        assert!(electron.join("Cookies").exists());

        // 4. Symlinked/junctioned Default profile folder is refused with zero files deleted.
        let mut f_profile = finding(brave_dirs, "chromium");
        f_profile.app = "Brave".into();
        scan(&mut f_profile);
        let outside_default = base.join("elsewhere").join("Default");
        redirect(&default_profile, &outside_default);

        let err = clean(&f_profile, &dirs, &base).unwrap_err();
        assert!(
            matches!(err, Refused::FolderChanged(_) | Refused::Linked(_)),
            "{err:?}"
        );
        assert!(outside_default.join("Cache").join("c.bin").exists());
        assert!(outside_default.join("GPUCache").join("g.bin").exists());
        assert!(outside_default.join("Bookmarks").exists());
        unlink(&default_profile);

        // 5. Symlinked/junctioned User Data folder is refused with zero files deleted.
        let mut f_userdata = finding(vec![user_data.join("ShaderCache")], "chromium");
        f_userdata.app = "Brave".into();
        scan(&mut f_userdata);
        let outside_userdata = base.join("elsewhere").join("User Data");
        redirect(&user_data, &outside_userdata);

        let err = clean(&f_userdata, &dirs, &base).unwrap_err();
        assert!(
            matches!(err, Refused::FolderChanged(_) | Refused::Linked(_)),
            "{err:?}"
        );
        assert!(outside_userdata.join("ShaderCache").join("s.bin").exists());
        assert!(outside_userdata.join("Local State").exists());
        unlink(&user_data);

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn refuses_protected_short_dot_brace_and_root_leftovers() {
        let (base, dirs, roaming) = leftover_setup("auth-leftover-protected");

        let microsoft = roaming.join("Microsoft");
        let mopper = roaming.join("Mopper");
        let short_plain = roaming.join("ab");
        let short_punct = roaming.join("a-b");
        let dot_dir = roaming.join(".hidden");
        let brace_dir = roaming.join("{12345678-1234-1234-1234-1234567890ab}");
        let valid_a = roaming.join("QzxValidLeftoverA");
        let valid_b = roaming.join("QzxValidLeftoverB");

        let files = [
            microsoft.join("data.bin"),
            mopper.join("state.bin"),
            short_plain.join("s.bin"),
            short_punct.join("p.bin"),
            dot_dir.join("h.bin"),
            brace_dir.join("g.bin"),
            roaming.join("root.bin"),
            valid_a.join("a.bin"),
            valid_b.join("b.bin"),
        ];
        for file in &files {
            write(file, 40);
        }
        settle();

        // Protected vendor folders, short (< 3 squashed chars) names, dot/brace
        // names, and the Roaming root itself must all be refused as FolderChanged.
        for disallowed in [
            microsoft,
            mopper,
            short_plain,
            short_punct,
            dot_dir,
            brace_dir,
            roaming,
        ] {
            let f = leftover(&disallowed, vec![]);
            assert_eq!(
                clean(&f, &dirs, &base).unwrap_err(),
                Refused::FolderChanged(disallowed.clone()),
                "disallowed leftover {} should be refused",
                rel(&disallowed)
            );
        }

        // Leftover findings with paths.len() != 1 or group != Group::Leftovers
        // must be refused as NotCleanable.
        let mut multi_path = leftover(&valid_a, vec![]);
        multi_path.paths.push(valid_b);
        scan(&mut multi_path);
        assert_eq!(
            clean(&multi_path, &dirs, &base).unwrap_err(),
            Refused::NotCleanable
        );

        let mut empty_paths = leftover(&valid_a, vec![]);
        empty_paths.paths.clear();
        assert_eq!(
            clean(&empty_paths, &dirs, &base).unwrap_err(),
            Refused::NotCleanable
        );

        let mut wrong_group = leftover(&valid_a, vec![]);
        wrong_group.group = Group::CachesTemp;
        assert_eq!(
            clean(&wrong_group, &dirs, &base).unwrap_err(),
            Refused::NotCleanable
        );

        for file in &files {
            assert!(file.exists(), "file {} must remain untouched", rel(file));
        }
        fs::remove_dir_all(&base).unwrap();
    }

    fn canonical_for_recycle_check(p: &Path) -> (PathBuf, String) {
        #[cfg(windows)]
        let expected_long = long_path_or_self(p);
        #[cfg(not(windows))]
        let expected_long = fs::canonicalize(p).unwrap();
        let expected_norm = norm(&expected_long);
        (expected_long, expected_norm)
    }

    #[test]
    fn validate_recycle_item_rejects_moved_single_file() {
        use platform::RecycleCheck;

        let (base, _, _) = setup("vri-single-file");
        let file_a = base.join("a.bin");
        let file_b = base.join("b.bin");
        write(&file_a, 100);
        write(&file_b, 100);
        settle();

        let (long_a, norm_a) = canonical_for_recycle_check(&file_a);
        let (long_b, norm_b) = canonical_for_recycle_check(&file_b);
        let limits = Limits {
            max: 100,
            cutoff: 0,
            before: now_unix(),
        };

        let mismatched =
            validate_recycle_item(&long_a, &long_b, &norm_b, "b.bin", false, 1, limits);
        assert!(
            matches!(
                mismatched,
                RecycleCheck::Failed(ref e)
                    if e.to_string().contains("it moved while Mopper was checking it")
            ),
            "expected moved-item error, got {mismatched:?}"
        );

        let matched = validate_recycle_item(&long_a, &long_a, &norm_a, "a.bin", false, 1, limits);
        assert!(
            matches!(matched, RecycleCheck::Allow),
            "expected Allow for matching single file, got {matched:?}"
        );

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn validate_recycle_item_enforces_child_containment_and_limits() {
        use platform::RecycleCheck;

        let (base, _, _) = setup("vri-child-contain");
        let root = base.join("target");
        let sub = root.join("sub");
        let ok_file = sub.join("ok.bin");
        let big_file = root.join("big.bin");
        let hard_file = root.join("hard.bin");
        let hard_peer = base.join("hard_peer.bin");
        let outside_file = base.join("outside").join("escape.bin");
        let linked_parent = root.join("linked_dir");
        let linked_target = base.join("elsewhere_dir");

        write(&ok_file, 100);
        write(&big_file, 250);
        write(&hard_file, 50);
        fs::hard_link(&hard_file, &hard_peer).unwrap();
        write(&outside_file, 50);
        write(&linked_parent.join("inner.bin"), 50);
        redirect(&linked_parent, &linked_target);

        let file_symlink = root.join("file_link.bin");
        #[cfg(unix)]
        let has_file_symlink = std::os::unix::fs::symlink(&outside_file, &file_symlink).is_ok();
        #[cfg(windows)]
        let has_file_symlink =
            std::os::windows::fs::symlink_file(&outside_file, &file_symlink).is_ok();

        settle();

        let (expected_long, expected_norm) = canonical_for_recycle_check(&root);
        let (outside_canon, _) = canonical_for_recycle_check(&outside_file);
        let limits = Limits {
            max: 150,
            cutoff: 0,
            before: now_unix(),
        };

        // 1. Child path outside expected_long is rejected by is_within(&real, expected_long).
        let outside_res = validate_recycle_item(
            &outside_canon,
            &expected_long,
            &expected_norm,
            "target",
            true,
            1,
            limits,
        );
        assert!(
            matches!(
                outside_res,
                RecycleCheck::Failed(ref e)
                    if e.to_string().contains("it moved while Mopper was checking it")
            ),
            "expected moved-item error for outside child, got {outside_res:?}"
        );

        // 2. Child reached through a symlinked/junctioned parent is rejected.
        let escaped_child = expected_long.join("linked_dir").join("inner.bin");
        let escaped_res = validate_recycle_item(
            &escaped_child,
            &expected_long,
            &expected_norm,
            "target",
            true,
            1,
            limits,
        );
        assert!(
            matches!(
                escaped_res,
                RecycleCheck::Failed(ref e)
                    if e.to_string().contains("it moved while Mopper was checking it")
            ),
            "expected moved-item error for child via symlinked parent, got {escaped_res:?}"
        );

        // 3. Symlink/junction child itself returns Changed.
        let linked_dir_res = validate_recycle_item(
            &expected_long.join("linked_dir"),
            &expected_long,
            &expected_norm,
            "target",
            true,
            1,
            limits,
        );
        assert!(
            matches!(linked_dir_res, RecycleCheck::Changed(_)),
            "expected Changed for symlink/junction child, got {linked_dir_res:?}"
        );

        if has_file_symlink {
            let file_link_res = validate_recycle_item(
                &expected_long.join("file_link.bin"),
                &expected_long,
                &expected_norm,
                "target",
                true,
                1,
                limits,
            );
            assert!(
                matches!(file_link_res, RecycleCheck::Changed(_)),
                "expected Changed for file symlink child, got {file_link_res:?}"
            );
        }

        // 4. Hard-linked child returns Linked.
        let hard_res = validate_recycle_item(
            &expected_long.join("hard.bin"),
            &expected_long,
            &expected_norm,
            "target",
            true,
            1,
            limits,
        );
        assert!(
            matches!(hard_res, RecycleCheck::Linked),
            "expected Linked for hard-linked child, got {hard_res:?}"
        );

        // 5. Over-limit child returns Changed(size).
        let over_limit_res = validate_recycle_item(
            &expected_long.join("big.bin"),
            &expected_long,
            &expected_norm,
            "target",
            true,
            1,
            limits,
        );
        assert!(
            matches!(over_limit_res, RecycleCheck::Changed(250)),
            "expected Changed(250) for over-limit child, got {over_limit_res:?}"
        );

        // 6. Valid child directory returns Allow.
        let child_dir_res = validate_recycle_item(
            &expected_long.join("sub"),
            &expected_long,
            &expected_norm,
            "target",
            true,
            1,
            limits,
        );
        assert!(
            matches!(child_dir_res, RecycleCheck::Allow),
            "expected Allow for valid child directory, got {child_dir_res:?}"
        );

        // 7. Valid child file returns Allow.
        let child_file_res = validate_recycle_item(
            &expected_long.join("sub").join("ok.bin"),
            &expected_long,
            &expected_norm,
            "target",
            true,
            1,
            limits,
        );
        assert!(
            matches!(child_file_res, RecycleCheck::Allow),
            "expected Allow for valid child file, got {child_file_res:?}"
        );

        unlink(&linked_parent);
        fs::remove_dir_all(&base).unwrap();
    }

    mod recycle_around_busy_tests {
        use super::*;

        #[test]
        fn busy_rule_root_leaves_everything_and_reports_root_path() {
            let (base, dirs, _) = leftover_setup("ra-busy-root");
            let dumps = dirs.local_appdata.as_ref().unwrap().join("CrashDumps");
            write(&dumps.join("root.dmp"), 50);
            write(&dumps.join("sub").join("nested.dmp"), 80);
            let child = run_as(&dumps, "zzq_ra_busy_root.exe");
            settle();

            let mut f = finding(vec![dumps.clone()], "crash-dumps");
            scan(&mut f);
            assert_eq!(f.action, Action::Recycle);
            assert_eq!(f.scope.min_age_days, 0);

            let res = clean(&f, &dirs, &base);
            stop(child);
            let r = res.unwrap();

            eprintln!(
                "RECYCLE AROUND BUSY ROOT: recycled {:?}; problems {}",
                r.recycled,
                rel_text(&format!("{:?}", r.problems))
            );
            assert!(r.recycled.is_empty());
            assert!(r.deleted.is_empty());
            assert!(dumps.exists());
            assert!(dumps.join("root.dmp").exists());
            assert!(dumps.join("sub").join("nested.dmp").exists());
            assert!(dumps.join("zzq_ra_busy_root.exe").exists());
            assert_eq!(
                r.problems,
                vec![format!(
                    "{} was left: a program running now was started from there.",
                    dumps.display()
                )]
            );
            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn nested_busy_subfolder_preserves_busy_leaf_and_recycles_siblings() {
            let (base, dirs, _) = leftover_setup("ra-busy-nested");
            let dumps = dirs.local_appdata.as_ref().unwrap().join("CrashDumps");
            let outer = dumps.join("outer");
            let busy_leaf = outer.join("busy_leaf");
            write(&dumps.join("top.dmp"), 30);
            write(&dumps.join("top_dir").join("a.dmp"), 40);
            write(&outer.join("outer_sibling.dmp"), 25);
            write(&outer.join("clean_sub").join("b.dmp"), 60);
            write(&busy_leaf.join("keep.dmp"), 35);
            write(&busy_leaf.join("deep").join("stay.dmp"), 45);
            let child = run_as(&busy_leaf, "zzq_ra_busy_nested.exe");
            settle();

            let mut f = finding(vec![dumps.clone()], "crash-dumps");
            scan(&mut f);
            assert_eq!(f.action, Action::Recycle);
            assert_eq!(f.scope.min_age_days, 0);

            let res = clean(&f, &dirs, &base);
            stop(child);
            let r = res.unwrap();

            eprintln!(
                "RECYCLE AROUND BUSY NESTED: recycled {:?}; problems {}",
                r.recycled,
                rel_text(&format!("{:?}", r.problems))
            );
            assert!(dumps.exists());
            assert!(outer.exists());
            assert!(busy_leaf.exists());
            assert!(busy_leaf.join("keep.dmp").exists());
            assert!(busy_leaf.join("deep").join("stay.dmp").exists());
            assert!(busy_leaf.join("zzq_ra_busy_nested.exe").exists());

            assert!(!dumps.join("top.dmp").exists());
            assert!(!dumps.join("top_dir").exists());
            assert!(!outer.join("outer_sibling.dmp").exists());
            assert!(!outer.join("clean_sub").exists());

            assert_eq!(
                (r.recycled.count, r.recycled.files, r.recycled.bytes),
                (4, 4, 155)
            );
            assert!(r.recycled.has("top.dmp"));
            assert!(r.recycled.has("top_dir"));
            assert!(r.recycled.has(&sep("outer/outer_sibling.dmp")));
            assert!(r.recycled.has(&sep("outer/clean_sub")));

            let expected_rel = format!("outer{}busy_leaf", std::path::MAIN_SEPARATOR);
            assert_eq!(
                r.problems,
                vec![format!(
                    "{expected_rel} was left: a program running now was started from there."
                )]
            );
            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn combines_excluded_paths_with_nested_busy_subfolder() {
            let (base, dirs, _) = leftover_setup("ra-busy-exclude");
            let dumps = dirs.local_appdata.as_ref().unwrap().join("CrashDumps");
            let outer = dumps.join("outer");
            let busy_leaf = outer.join("busy_leaf");
            let excl_dir = outer.join("excluded_sub");
            let excl_file = dumps.join("excluded.dmp");
            write(&excl_file, 20);
            write(&excl_dir.join("keep.dmp"), 30);
            write(&busy_leaf.join("active.dmp"), 40);
            write(&outer.join("drop_in_outer.dmp"), 25);
            write(&dumps.join("drop_root.dmp"), 50);
            write(&dumps.join("drop_dir").join("old.dmp"), 65);
            let child = run_as(&busy_leaf, "zzq_ra_busy_exclude.exe");
            settle();

            let mut f = finding(vec![dumps.clone()], "crash-dumps");
            scan(&mut f);
            f.exclude = vec![excl_dir.clone(), excl_file.clone()];
            assert_eq!(f.action, Action::Recycle);
            assert_eq!(f.scope.min_age_days, 0);

            let res = clean(&f, &dirs, &base);
            stop(child);
            let r = res.unwrap();

            eprintln!(
                "RECYCLE AROUND BUSY EXCLUDE: recycled {:?}; kept {:?}; problems {}",
                r.recycled,
                r.kept,
                rel_text(&format!("{:?}", r.problems))
            );
            assert!(dumps.exists());
            assert!(excl_file.exists());
            assert!(excl_dir.join("keep.dmp").exists());
            assert!(r.kept.is_empty());

            assert!(busy_leaf.exists());
            assert!(busy_leaf.join("active.dmp").exists());
            assert!(busy_leaf.join("zzq_ra_busy_exclude.exe").exists());

            assert!(!dumps.join("drop_root.dmp").exists());
            assert!(!dumps.join("drop_dir").exists());
            assert!(!outer.join("drop_in_outer.dmp").exists());

            assert_eq!(
                (r.recycled.count, r.recycled.files, r.recycled.bytes),
                (3, 3, 140)
            );
            assert!(r.recycled.has("drop_root.dmp"));
            assert!(r.recycled.has("drop_dir"));
            assert!(r.recycled.has(&sep("outer/drop_in_outer.dmp")));

            let expected_rel = format!("outer{}busy_leaf", std::path::MAIN_SEPARATOR);
            assert_eq!(
                r.problems,
                vec![format!(
                    "{expected_rel} was left: a program running now was started from there."
                )]
            );
            fs::remove_dir_all(&base).unwrap();
        }
    }

    mod chromium_not_running_tests {
        use super::*;

        fn wait_for_process_exit(name: &str) {
            let start = std::time::Instant::now();
            while platform::running_processes()
                .unwrap()
                .iter()
                .any(|p| p.name.eq_ignore_ascii_case(name))
            {
                assert!(
                    start.elapsed() < std::time::Duration::from_secs(20),
                    "{name} still listed as running after stop"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }

        #[test]
        fn obsidian_running_refuses_preserves_files_and_cleans_after_exit() {
            let (base, dirs, _) = setup("chromium-obsidian-running");
            let local = dirs.local_appdata.as_ref().unwrap().clone();
            let obsidian = local.join("Obsidian");
            let cache_file = obsidian.join("Cache").join("data_1");
            let gpu_file = obsidian.join("GPUCache").join("gpu.bin");
            write(&cache_file, 120);
            write(&gpu_file, 80);
            settle();

            let findings = chromium_findings_for(&dirs);
            let f = findings
                .into_iter()
                .find(|f| f.rule == Some("chromium") && f.app == "Obsidian")
                .expect("expected known chromium finding for Obsidian");
            assert_eq!((f.files, f.bytes), (2, 200));

            let child = run_as(&base.join("bin"), "obsidian.exe");
            let refused = clean(&f, &dirs, &base);
            let cache_kept = cache_file.exists();
            let gpu_kept = gpu_file.exists();
            stop(child);
            wait_for_process_exit("obsidian.exe");

            let after_exit = clean(&f, &dirs, &base);
            eprintln!(
                "CHROMIUM RUNNING (Obsidian): while open: {:?}; kept: ({cache_kept}, {gpu_kept}); after exit: {:?}",
                refused.as_ref().map(|_| ()).map_err(|e| e.text()),
                after_exit.as_ref().map(|r| (r.deleted.files, r.deleted.bytes))
            );
            assert!(
                matches!(
                    &refused,
                    Err(Refused::AppRunning { app, exe })
                        if app == "Obsidian" && exe.eq_ignore_ascii_case("obsidian.exe")
                ),
                "{refused:?}"
            );
            assert!(cache_kept && gpu_kept);

            let report = after_exit.unwrap();
            assert!(report.problems.is_empty(), "{:?}", report.problems);
            assert_eq!((report.deleted.files, report.deleted.bytes), (2, 200));
            assert!(!cache_file.exists());
            assert!(!gpu_file.exists());
            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn figma_secondary_exe_refuses_figma_but_allows_notion_cleanup() {
            let (base, dirs, _) = setup("chromium-figma-notion");
            let local = dirs.local_appdata.as_ref().unwrap().clone();

            let figma = local.join("Figma");
            let figma_cache = figma.join("Cache").join("f_data");
            let figma_gpu = figma.join("GPUCache").join("f_gpu.bin");
            write(&figma_cache, 150);
            write(&figma_gpu, 90);

            let notion = local.join("Notion");
            let notion_cache = notion.join("Cache").join("n_data");
            let notion_gpu = notion.join("GPUCache").join("n_gpu.bin");
            write(&notion_cache, 110);
            write(&notion_gpu, 70);
            settle();

            let findings = chromium_findings_for(&dirs);
            let f_figma = findings
                .iter()
                .find(|f| f.rule == Some("chromium") && f.app == "Figma")
                .expect("expected known chromium finding for Figma")
                .clone();
            let f_notion = findings
                .iter()
                .find(|f| f.rule == Some("chromium") && f.app == "Notion")
                .expect("expected known chromium finding for Notion")
                .clone();
            assert_eq!((f_figma.files, f_figma.bytes), (2, 240));
            assert_eq!((f_notion.files, f_notion.bytes), (2, 180));

            let child = run_as(&base.join("bin"), "figma_agent.exe");
            let figma_refused = clean(&f_figma, &dirs, &base);
            let figma_cache_kept = figma_cache.exists();
            let figma_gpu_kept = figma_gpu.exists();
            let notion_cleaned = clean(&f_notion, &dirs, &base);
            let notion_cache_gone = !notion_cache.exists();
            let notion_gpu_gone = !notion_gpu.exists();
            stop(child);
            wait_for_process_exit("figma_agent.exe");

            let figma_after_exit = clean(&f_figma, &dirs, &base);
            eprintln!(
                "CHROMIUM MULTI-EXE (Figma/Notion): figma while agent open: {:?}; notion while agent open: {:?}; figma after exit: {:?}",
                figma_refused.as_ref().map(|_| ()).map_err(|e| e.text()),
                notion_cleaned.as_ref().map(|r| (r.deleted.files, r.deleted.bytes)),
                figma_after_exit.as_ref().map(|r| (r.deleted.files, r.deleted.bytes))
            );

            assert!(
                matches!(
                    &figma_refused,
                    Err(Refused::AppRunning { app, exe })
                        if app == "Figma" && exe.eq_ignore_ascii_case("figma_agent.exe")
                ),
                "{figma_refused:?}"
            );
            assert!(figma_cache_kept && figma_gpu_kept);

            let notion_report = notion_cleaned.unwrap();
            assert!(
                notion_report.problems.is_empty(),
                "{:?}",
                notion_report.problems
            );
            assert_eq!(
                (notion_report.deleted.files, notion_report.deleted.bytes),
                (2, 180)
            );
            assert!(notion_cache_gone && notion_gpu_gone);

            let figma_report = figma_after_exit.unwrap();
            assert!(
                figma_report.problems.is_empty(),
                "{:?}",
                figma_report.problems
            );
            assert_eq!(
                (figma_report.deleted.files, figma_report.deleted.bytes),
                (2, 240)
            );
            assert!(!figma_cache.exists());
            assert!(!figma_gpu.exists());
            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn chromium_refuses_when_process_list_cannot_be_read() {
            let (base, dirs, _) = setup("chromium-no-proc-list");
            let local = dirs.local_appdata.as_ref().unwrap().clone();
            let obsidian = local.join("Obsidian");
            let cache_file = obsidian.join("Cache").join("data_1");
            let gpu_file = obsidian.join("GPUCache").join("gpu.bin");
            write(&cache_file, 130);
            write(&gpu_file, 70);
            settle();

            let findings = chromium_findings_for(&dirs);
            let f = findings
                .into_iter()
                .find(|f| f.rule == Some("chromium") && f.app == "Obsidian")
                .expect("expected known chromium finding for Obsidian");
            assert_eq!((f.files, f.bytes), (2, 200));

            FAIL_PROCESS_LIST.with(|c| c.set(true));
            let res = clean(&f, &dirs, &base);
            clear_faults();

            eprintln!(
                "CHROMIUM NO PROCESS LIST: {:?}",
                res.as_ref().map(|_| ()).map_err(|e| e.text())
            );
            assert!(
                matches!(&res, Err(Refused::CantCheckRunning(e)) if e.technical() == Some("injected for a test") && !e.message().contains("injected for a test")),
                "{res:?}"
            );
            assert!(cache_file.exists());
            assert!(gpu_file.exists());
            fs::remove_dir_all(&base).unwrap();
        }
    }

    mod recycle_toctou_validation_tests {
        use super::*;
        use std::sync::{Arc, Mutex};

        #[test]
        fn validate_recycle_item_rejects_moved_whole_folder_root() {
            use platform::RecycleCheck;

            let (base, _, _) = setup("vri-root-moved");
            let parent = base.join("parent");
            let folder = parent.join("target");
            let elsewhere = base.join("elsewhere_parent");
            write(&folder.join("a.bin"), 40);
            redirect(&parent, &elsewhere);
            settle();

            let expected_long = long_path_or_self(&folder);
            let expected_norm = norm(&expected_long);
            let limits = Limits {
                max: 40,
                cutoff: 0,
                before: now_unix(),
            };

            let res = validate_recycle_item(
                &expected_long,
                &expected_long,
                &expected_norm,
                "target",
                true,
                1,
                limits,
            );
            assert!(
                matches!(
                    res,
                    RecycleCheck::Failed(ref e)
                        if e.to_string().contains("it moved while Mopper was checking it")
                ),
                "expected moved-item error for redirected whole-folder root, got {res:?}"
            );

            unlink(&parent);
            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn validate_recycle_item_rejects_whole_folder_with_cloud_file() {
            use platform::RecycleCheck;

            let (base, _, _) = setup("vri-root-cloud");
            let root = base.join("target");
            write(&root.join("cloud.bin"), 80);
            settle();

            let (expected_long, expected_norm) = canonical_for_recycle_check(&root);
            let limits = Limits {
                max: 80,
                cutoff: 0,
                before: now_unix(),
            };

            CLOUD_OF.with(|c| *c.borrow_mut() = Some("cloud.bin".into()));
            let res = validate_recycle_item(
                &expected_long,
                &expected_long,
                &expected_norm,
                "target",
                true,
                1,
                limits,
            );
            clear_faults();

            assert!(
                matches!(res, RecycleCheck::Cloud),
                "expected Cloud for whole-folder root containing a cloud file, got {res:?}"
            );

            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn validate_recycle_item_checks_whole_folder_size_count_and_freshness() {
            use platform::RecycleCheck;

            let (base, _, _) = setup("vri-root-limits");
            let root = base.join("target");
            write(&root.join("a.bin"), 40);
            write(&root.join("b.bin"), 60);
            settle();

            let (expected_long, expected_norm) = canonical_for_recycle_check(&root);
            let measured = measure(&expected_long, None).unwrap();
            assert_eq!((measured.bytes, measured.files), (100, 2));
            let before = now_unix();

            let allow = validate_recycle_item(
                &expected_long,
                &expected_long,
                &expected_norm,
                "target",
                true,
                2,
                Limits {
                    max: 100,
                    cutoff: 0,
                    before,
                },
            );
            assert!(
                matches!(allow, RecycleCheck::Allow),
                "expected Allow for matching whole folder, got {allow:?}"
            );

            let wrong_size = validate_recycle_item(
                &expected_long,
                &expected_long,
                &expected_norm,
                "target",
                true,
                2,
                Limits {
                    max: 99,
                    cutoff: 0,
                    before,
                },
            );
            assert!(
                matches!(wrong_size, RecycleCheck::Changed(100)),
                "expected Changed(100) for wrong byte size, got {wrong_size:?}"
            );

            let wrong_count = validate_recycle_item(
                &expected_long,
                &expected_long,
                &expected_norm,
                "target",
                true,
                1,
                Limits {
                    max: 100,
                    cutoff: 0,
                    before,
                },
            );
            assert!(
                matches!(wrong_count, RecycleCheck::Changed(100)),
                "expected Changed(100) for wrong expected_files, got {wrong_count:?}"
            );

            let newer_than_before = validate_recycle_item(
                &expected_long,
                &expected_long,
                &expected_norm,
                "target",
                true,
                2,
                Limits {
                    max: 100,
                    cutoff: 0,
                    before: measured.newest_m.saturating_sub(1),
                },
            );
            assert!(
                matches!(newer_than_before, RecycleCheck::Changed(100)),
                "expected Changed(100) for file newer than limits.before, got {newer_than_before:?}"
            );

            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn recycle_unit_reports_read_file_details_when_listed_sibling_vanishes() {
            let (base, dirs, roaming) = leftover_setup("ru-sib-vanish");
            let lo = roaming.join("QzxvSibVanish");
            write(&lo.join("first.bin"), 40);
            write(&lo.join("second.bin"), 60);
            write(&lo.join("Saves").join("slot.sav"), 10);
            settle();
            let saves = crate::model::PersonalData {
                label: "Saved progress".into(),
                path: lo.join("Saves"),
                bytes: 10,
            };
            let f = leftover(&lo, vec![saves]);
            settle();

            let mutated: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
            let mutated_in_hook = Arc::clone(&mutated);
            let mut once = false;
            set_hook(move |stage, parent, shown| {
                if stage == "before recycle"
                    && (shown == "first.bin" || shown == "second.bin")
                    && !once
                {
                    once = true;
                    let other = if shown == "first.bin" {
                        "second.bin"
                    } else {
                        "first.bin"
                    };
                    fs::remove_file(parent.join(other)).unwrap();
                    *mutated_in_hook.lock().unwrap() = Some(other.to_string());
                }
            });
            let res = clean(&f, &dirs, &base);
            clear_faults();
            let r = res.unwrap();

            let other = mutated
                .lock()
                .unwrap()
                .clone()
                .expect("before recycle hook must have run on the first sibling");
            assert_eq!(r.recycled.files, 1);
            assert!(r.deleted.is_empty());
            assert_eq!(
                r.problems,
                vec![format!(
                    "{other} was left: Mopper couldn't read its details."
                )]
            );
            assert!(lo.join("Saves").join("slot.sav").exists());
            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn recycle_unit_records_changed_when_listed_sibling_becomes_directory() {
            let (base, dirs, roaming) = leftover_setup("ru-sib-dir");
            let lo = roaming.join("QzxvSibDir");
            write(&lo.join("first.bin"), 40);
            write(&lo.join("second.bin"), 60);
            write(&lo.join("Saves").join("slot.sav"), 10);
            settle();
            let saves = crate::model::PersonalData {
                label: "Saved progress".into(),
                path: lo.join("Saves"),
                bytes: 10,
            };
            let f = leftover(&lo, vec![saves]);
            settle();

            let mutated: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
            let mutated_in_hook = Arc::clone(&mutated);
            let mut once = false;
            set_hook(move |stage, parent, shown| {
                if stage == "before recycle"
                    && (shown == "first.bin" || shown == "second.bin")
                    && !once
                {
                    once = true;
                    let other = if shown == "first.bin" {
                        "second.bin"
                    } else {
                        "first.bin"
                    };
                    let target = parent.join(other);
                    fs::remove_file(&target).unwrap();
                    fs::create_dir(&target).unwrap();
                    *mutated_in_hook.lock().unwrap() = Some(other.to_string());
                }
            });
            let res = clean(&f, &dirs, &base);
            clear_faults();
            let r = res.unwrap();

            let other = mutated
                .lock()
                .unwrap()
                .clone()
                .expect("before recycle hook must have run on the first sibling");
            assert_eq!(r.recycled.files, 1);
            assert!(r.problems.is_empty(), "{:?}", r.problems);
            assert_eq!(r.changed.names.len(), 1);
            assert_eq!(r.changed.names[0].0, other);
            assert!(lo.join(&other).is_dir());
            assert!(lo.join("Saves").join("slot.sav").exists());
            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn recycle_unit_records_changed_when_listed_sibling_becomes_reparse_point() {
            let (base, dirs, roaming) = leftover_setup("ru-sib-link");
            let lo = roaming.join("QzxvSibLink");
            write(&lo.join("first.bin"), 40);
            write(&lo.join("second.bin"), 60);
            write(&lo.join("Saves").join("slot.sav"), 10);
            let outside = base.join("outside.bin");
            write(&outside, 25);
            let elsewhere = base.join("elsewhere_dir");
            settle();
            let saves = crate::model::PersonalData {
                label: "Saved progress".into(),
                path: lo.join("Saves"),
                bytes: 10,
            };
            let f = leftover(&lo, vec![saves]);
            settle();

            let mutated: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
            let mutated_in_hook = Arc::clone(&mutated);
            let outside_clone = outside.clone();
            let elsewhere_clone = elsewhere.clone();
            let mut once = false;
            set_hook(move |stage, parent, shown| {
                if stage == "before recycle"
                    && (shown == "first.bin" || shown == "second.bin")
                    && !once
                {
                    once = true;
                    let other = if shown == "first.bin" {
                        "second.bin"
                    } else {
                        "first.bin"
                    };
                    let target = parent.join(other);
                    fs::remove_file(&target).unwrap();
                    #[cfg(unix)]
                    {
                        let _ = &elsewhere_clone;
                        std::os::unix::fs::symlink(&outside_clone, &target).unwrap();
                    }
                    #[cfg(windows)]
                    {
                        let _ = &outside_clone;
                        fs::create_dir(&target).unwrap();
                        redirect(&target, &elsewhere_clone);
                    }
                    *mutated_in_hook.lock().unwrap() = Some(other.to_string());
                }
            });
            let res = clean(&f, &dirs, &base);
            clear_faults();
            let r = res.unwrap();

            let other = mutated
                .lock()
                .unwrap()
                .clone()
                .expect("before recycle hook must have run on the first sibling");
            assert_eq!(r.recycled.files, 1);
            assert!(r.problems.is_empty(), "{:?}", r.problems);
            assert_eq!(r.changed.names.len(), 1);
            assert_eq!(r.changed.names[0].0, other);
            assert!(fs::symlink_metadata(lo.join(&other)).is_ok());
            assert!(outside.exists());
            assert!(lo.join("Saves").join("slot.sav").exists());

            unlink(&lo.join(&other));
            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn recycle_unit_ignores_vanished_target_without_problem_or_deleted_count() {
            let (r, base, lo, _) = swap_before_recycle("rvanish", |p, _| {
                fs::remove_file(p).unwrap();
                "removed before recycle".into()
            });

            assert_eq!(r.recycled.files, 0);
            assert_eq!(r.deleted.files, 0);
            assert_eq!(r.deleted.bytes, 0);
            assert!(r.problems.is_empty(), "{:?}", r.problems);
            assert!(!lo.join("target.bin").exists());
            assert!(lo.join("Saves").join("slot.sav").exists());
            fs::remove_dir_all(&base).unwrap();
        }

        #[cfg(not(windows))]
        #[test]
        fn an_item_windows_reports_not_found_but_still_there_is_reported() {
            let (base, dirs, roaming) = leftover_setup("nf-there");
            let lo = roaming.join("QzxvNfThere");
            let name = format!("{}.bin", platform::TEST_NOT_FOUND);
            write(&lo.join(&name), 50);
            // Kept data makes the folder go item by item, not whole.
            write(&lo.join("Saves").join("slot.sav"), 10);
            settle();
            let saves = crate::model::PersonalData {
                label: "Saved progress".into(),
                path: lo.join("Saves"),
                bytes: 10,
            };
            let f = leftover(&lo, vec![saves]);
            settle();
            let r = clean(&f, &dirs, &base).unwrap();

            assert!(lo.join(&name).exists());
            assert_eq!((r.recycled.files, r.deleted.files), (0, 0));
            assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
            assert!(r.problems[0].contains(&name), "{:?}", r.problems);
            fs::remove_dir_all(&base).unwrap();
        }

        #[cfg(not(windows))]
        #[test]
        fn a_folder_gone_after_a_not_found_report_is_not_dropped_from_the_receipt() {
            let (base, dirs, roaming) = leftover_setup("nf-dir");
            let lo = roaming.join("QzxvNfDir");
            write(&lo.join("sub").join("x.bin"), 50);
            write(&lo.join("Saves").join("slot.sav"), 10);
            settle();
            let saves = crate::model::PersonalData {
                label: "Saved progress".into(),
                path: lo.join("Saves"),
                bytes: 10,
            };
            let f = leftover(&lo, vec![saves]);
            settle();
            set_hook(|stage, parent, shown| {
                if stage == "before recycle" && shown == "sub" {
                    fs::remove_dir_all(parent.join("sub")).unwrap();
                }
            });
            let r = clean(&f, &dirs, &base).unwrap();
            clear_faults();

            assert_eq!(r.deleted.bytes, 50);
            assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
            assert!(
                r.problems[0].contains("can't tell whether it's in the Recycle Bin"),
                "{:?}",
                r.problems
            );
            assert!(lo.join("Saves").join("slot.sav").exists());
            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn cooperative_cancel_preserves_pre_stop_diagnostics_and_prepends_stop_note() {
            let (base, dirs, roaming) = leftover_setup("cancel-diag");
            let lo = roaming.join("QzxvCancelDiag");
            write(&lo.join("changed_small.bin"), 40);
            write(&lo.join("changed_big.bin"), 60);
            let outside = base.join("outside_link.bin");
            write(&outside, 50);
            fs::hard_link(&outside, lo.join("linked.bin")).unwrap();
            write(&lo.join("Saves").join("slot.sav"), 10);
            write(&lo.join("sub1").join("x.bin"), 30);
            write(&lo.join("sub2").join("y.bin"), 35);
            settle();

            let saves = crate::model::PersonalData {
                label: "Saved progress".into(),
                path: lo.join("Saves"),
                bytes: 10,
            };
            let f = leftover(&lo, vec![saves]);
            settle();

            // Grow two top-level files after the scan so recycle_unit records them in r.changed.
            write(&lo.join("changed_small.bin"), 150);
            write(&lo.join("changed_big.bin"), 300);

            let cancel = Arc::new(AtomicBool::new(false));
            let cancel_in_hook = Arc::clone(&cancel);
            set_hook(move |stage, _, shown| {
                if stage == "before recycle" && (shown == "sub1" || shown == "sub2") {
                    cancel_in_hook.store(true, Relaxed);
                }
            });
            let log = Mutex::new(Log::default());
            let r = clean_logged(&f, &dirs, &base, &log, &cancel).unwrap();
            clear_faults();

            assert!(r.stopped, "expected stopped receipt");
            assert!(r.free_before.is_some() && r.free_after.is_some());
            assert_eq!(r.changed.count, 2);
            assert_eq!(
                r.changed.names,
                vec![
                    ("changed_big.bin".to_string(), 300),
                    ("changed_small.bin".to_string(), 150),
                ]
            );
            assert_eq!(r.problems.len(), 2, "{:?}", r.problems);
            assert_eq!(r.problems[0], USER_STOPPED);
            assert!(
                r.problems[1].contains("linked.bin"),
                "expected pre-stop hard-link problem preserved after stop note: {:?}",
                r.problems
            );
            assert!(lo.join("sub1").join("x.bin").exists());
            assert!(lo.join("sub2").join("y.bin").exists());
            assert!(lo.join("Saves").join("slot.sav").exists());

            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn concurrent_not_found_during_delete_is_not_logged_as_problem() {
            let (base, dirs, ex) = setup("del-notfound");
            write(&ex.join("thumbcache_16.db"), 40);
            write(&ex.join("thumbcache_32.db"), 60);
            let f = scanned(vec![ex.clone()]);

            let removed_in_hook = Arc::new(AtomicBool::new(false));
            let removed_flag = Arc::clone(&removed_in_hook);
            set_hook(move |stage, dir, name| {
                if stage == "listed" && name == "thumbcache_32.db" {
                    fs::remove_file(dir.join(name)).unwrap();
                    removed_flag.store(true, Relaxed);
                }
            });
            let res = clean(&f, &dirs, &base);
            clear_faults();
            let r = res.unwrap();

            assert!(
                removed_in_hook.load(Relaxed),
                "listed hook must have removed thumbcache_32.db before remove_checked"
            );
            assert_eq!(r.deleted.files, 1);
            assert_eq!(r.deleted.bytes, 40);
            assert!(r.problems.is_empty(), "{:?}", r.problems);
            assert!(r.in_use.is_empty());
            assert!(r.denied.is_empty());
            assert!(r.changed.is_empty());
            assert!(listing(&ex).is_empty());

            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn recycle_unit_refuses_whole_folder_that_becomes_cloud_before_recycle() {
            let (base, dirs, roaming) = leftover_setup("rdir-cloud");
            let lo = roaming.join("QzxvCloudDir");
            write(&lo.join("cloud.bin"), 60);
            settle();
            let f = leftover(&lo, vec![]);
            settle();

            let mut once = false;
            set_hook(move |stage, _, shown| {
                if stage == "before recycle" && shown == "QzxvCloudDir" && !once {
                    once = true;
                    CLOUD_OF.with(|c| *c.borrow_mut() = Some("cloud.bin".into()));
                }
            });
            let res = clean(&f, &dirs, &base);
            clear_faults();
            let r = res.unwrap();

            assert_eq!(r.recycled.files, 0);
            assert_eq!(r.deleted.files, 0);
            assert_eq!(
                r.problems,
                vec![
                    "QzxvCloudDir was left: it holds files that are only in the cloud (OneDrive). Recycling them would delete them from OneDrive too."
                ]
            );
            assert!(lo.exists());
            assert!(lo.join("cloud.bin").exists());
            fs::remove_dir_all(&base).unwrap();
        }
    }

    mod anchored_age_cutoff_tests {
        use super::*;
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        fn set_age_days(p: &Path, now: u64, days: u64) {
            let then = UNIX_EPOCH + Duration::from_secs(now.saturating_sub(days * 86_400));
            let times = fs::FileTimes::new().set_modified(then);
            #[cfg(windows)]
            let times = std::os::windows::fs::FileTimesExt::set_created(times, then);
            fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_times(times)
                .unwrap();
        }

        #[test]
        fn clean_anchors_age_cutoff_to_measured_at_and_preserves_budget() {
            let (base, mut dirs, _) = leftover_setup("anchored-age-cutoff");
            let temp = base.join("Temp");
            dirs.temp = Some(temp.clone());
            let old = temp.join("old.tmp");
            let crossed = temp.join("crossed.tmp");
            write(&old, 100);
            write(&crossed, 100);

            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            // `old` was 8 days old at measured_at (now - 2d); `crossed` was only
            // 6 days old at measured_at, so it crossed min_age_days (7d) after
            // scan time while still having mtime < measured_at.
            set_age_days(&old, now, 10);
            set_age_days(&crossed, now, 8);
            let ages_settable = cfg!(windows) || !birth_known(&old);

            let mut f = finding(vec![temp.clone()], "user-temp");
            f.measured_at = now.saturating_sub(2 * 86_400);
            let cancel = AtomicBool::new(false);
            let s = crate::scanner::measure_paths_at(&f.paths, f.scope, f.measured_at, &cancel);
            f.bytes = s.bytes;
            f.files = s.files;
            f.seen = s.seen;

            let r = clean(&f, &dirs, &base).unwrap();
            if ages_settable {
                assert_eq!((f.files, f.bytes), (1, 100));
                assert!(r.problems.is_empty(), "{:?}", r.problems);
                assert!(
                    r.changed.is_empty(),
                    "crossed file must be excluded by age, not hit the budget guard: {:?}",
                    r.changed
                );
                assert_eq!((r.recycled.files, r.recycled.bytes), (1, 100));
                assert!(
                    !old.exists(),
                    "file old enough at measured_at must be recycled"
                );
                assert!(
                    crossed.exists(),
                    "file crossing min_age_days after measured_at must be left alone"
                );
            } else {
                assert_eq!((f.files, f.bytes), (0, 0));
                assert!(r.recycled.is_empty());
                assert!(old.exists());
                assert!(crossed.exists());
            }
            fs::remove_dir_all(&base).unwrap();
        }

        fn set_mtime(p: &Path, unix_secs: u64) {
            let when = UNIX_EPOCH + Duration::from_secs(unix_secs);
            let times = fs::FileTimes::new().set_modified(when);
            fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_times(times)
                .unwrap();
        }

        #[test]
        fn anchored_cutoff_anchors_to_measured_at_and_never_loosens() {
            let day = 86_400u64;
            let aged = Scope {
                min_age_days: 7,
                only_files: &[],
            };
            let unaged = Scope {
                min_age_days: 0,
                only_files: &[],
            };
            let now = 1_700_000_000u64;

            // Unaged rules always have cutoff 0.
            assert_eq!(anchored_cutoff(unaged, now - 2 * day, now), 0);
            assert_eq!(anchored_cutoff(unaged, 0, now), 0);

            // Synthetic unmeasured findings (measured_at == 0) fall back to now.
            assert_eq!(anchored_cutoff(aged, 0, now), aged.cutoff_at(now));

            // Normal case: measured_at < now -> strictly tighter cutoff anchored to measured_at.
            let measured = now - 2 * day;
            assert_eq!(
                anchored_cutoff(aged, measured, now),
                aged.cutoff_at(measured)
            );
            assert!(anchored_cutoff(aged, measured, now) < aged.cutoff_at(now));

            // Clock moved backwards (measured_at > now): never looser than now.
            assert_eq!(
                anchored_cutoff(aged, now + 2 * day, now),
                aged.cutoff_at(now)
            );

            // Small measured_at that would saturate cutoff_at to 0 never disables age filtering.
            assert_eq!(anchored_cutoff(aged, 100, now), 1);
            assert_eq!(anchored_cutoff(aged, 7 * day, now), 1);
        }

        #[test]
        fn run_with_anchored_cutoff_leaves_files_crossing_age_after_measured_at() {
            let (base, _dirs, _) = leftover_setup("anchored-run-cutoff");
            let temp = base.join("Temp");
            let old = temp.join("old.tmp");
            let crossed = temp.join("crossed.tmp");
            write(&old, 100);
            write(&crossed, 100);

            let base_mtime = crate::model::unix_secs(fs::metadata(&old).unwrap().modified());
            // `old` is 8d old at measured_at; `crossed` is 6d old at measured_at
            // and 8d old at sim_now, while still having mtime < measured_at.
            set_mtime(&crossed, base_mtime + 2 * 86_400);

            let mut f = finding(vec![temp.clone()], "user-temp");
            f.measured_at = base_mtime + 8 * 86_400;
            let sim_now = base_mtime + 10 * 86_400;
            let cancel = AtomicBool::new(false);
            let s = crate::scanner::measure_paths_at(&f.paths, f.scope, f.measured_at, &cancel);
            f.bytes = s.bytes;
            f.files = s.files;
            f.seen = s.seen;
            assert_eq!((f.files, f.bytes), (1, 100));

            let log = Mutex::new(Log::default());
            let mut run = Run {
                f: &f,
                r: Receipt {
                    measured: f.bytes,
                    ..Default::default()
                },
                budget: f.reclaimable(),
                cutoff: anchored_cutoff(f.scope, f.measured_at, sim_now),
                log: &log,
                cancel: &cancel,
                at: temp.clone(),
                busy: Vec::new(),
                recycler: None,
            };
            run.recycle();

            assert!(run.r.problems.is_empty(), "{:?}", run.r.problems);
            assert!(
                run.r.changed.is_empty(),
                "crossed file must be excluded by age without hitting budget: {:?}",
                run.r.changed
            );
            assert_eq!((run.r.recycled.files, run.r.recycled.bytes), (1, 100));
            assert!(
                !old.exists(),
                "file old enough at measured_at must be recycled"
            );
            assert!(
                crossed.exists(),
                "file crossing min_age_days after measured_at must stay on disk"
            );
            fs::remove_dir_all(&base).unwrap();
        }
    }

    mod leftover_owner_with_dirs_tests {
        use super::*;
        use crate::leftovers::OwnerIndex;
        use crate::platform::{AppSource, InstalledApp};

        fn app_with_location(
            name: &str,
            publisher: &str,
            location: Option<PathBuf>,
        ) -> InstalledApp {
            InstalledApp {
                name: name.into(),
                publisher: publisher.into(),
                location,
                source: AppSource::Programs,
                entry: None,
                removable: true,
            }
        }

        fn authorise_id(
            f: &Finding,
            dirs: &KnownDirs,
            batch: &mut CleanBatch,
        ) -> Result<&'static str, Refused> {
            authorise(f, dirs, batch).map(|r| r.id)
        }

        fn broad_root_setup(tag: &str) -> (PathBuf, KnownDirs, PathBuf) {
            let (base, mut dirs, _) = leftover_setup(tag);
            let pf = base.join("Program Files");
            fs::create_dir_all(&pf).unwrap();
            dirs.program_files = Some(pf.clone());
            dirs.userprofile = Some(base.clone());
            (base, dirs, pf)
        }

        #[test]
        fn leftover_under_broad_root_is_allowed_when_unrelated_app_records_that_root() {
            let (base, dirs, pf) = broad_root_setup("lo-broad-root-allowed");
            let lo = pf.join("QzxOrphanApp");
            write(&lo.join("data.bin"), 32);
            let f = leftover(&lo, vec![]);

            // An unrelated installed app records the broad root itself (and
            // another records userprofile, which contains Program Files here).
            let apps = vec![
                app_with_location("Unrelated Broad Tool", "Other Corp", Some(pf.clone())),
                app_with_location("Another Home Tool", "Different Inc", Some(base.clone())),
            ];
            assert!(
                OwnerIndex::with_dirs(&apps, &dirs)
                    .owner(&lo, "QzxOrphanApp")
                    .is_none(),
                "scan discovery should treat QzxOrphanApp as unowned"
            );

            let mut batch = CleanBatch::new();
            batch.installed_apps = Some(apps);
            let rule = authorise(&f, &dirs, &mut batch)
                .expect("leftover under broad root should be authorised");
            assert_eq!(rule.id, "leftover");

            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn leftover_still_refused_when_installed_app_owns_folder_or_matches_name() {
            let (base, dirs, pf) = broad_root_setup("lo-owned-refused");
            let lo = pf.join("QzxOwnedTarget");
            write(&lo.join("bin/app.bin"), 32);
            let f = leftover(&lo, vec![]);

            // 1. Installed app's own folder IS the leftover.
            let exact_apps = vec![app_with_location(
                "Completely Unrelated App",
                "Other Vendor",
                Some(lo.clone()),
            )];
            assert!(OwnerIndex::with_dirs(&exact_apps, &dirs)
                .owner(&lo, "QzxOwnedTarget")
                .is_some());
            let mut batch = CleanBatch::new();
            batch.installed_apps = Some(exact_apps);
            assert_eq!(
                authorise_id(&f, &dirs, &mut batch).unwrap_err(),
                Refused::NowInstalled("Completely Unrelated App".into())
            );

            // 2. Installed app's own folder IS INSIDE the leftover.
            let inside_apps = vec![app_with_location(
                "Nested Runtime Tool",
                "Other Vendor",
                Some(lo.join("bin")),
            )];
            assert!(OwnerIndex::with_dirs(&inside_apps, &dirs)
                .owner(&lo, "QzxOwnedTarget")
                .is_some());
            let mut batch = CleanBatch::new();
            batch.installed_apps = Some(inside_apps);
            assert_eq!(
                authorise_id(&f, &dirs, &mut batch).unwrap_err(),
                Refused::NowInstalled("Nested Runtime Tool".into())
            );

            // 3. Installed app's own folder CONTAINS the candidate in a way
            //    the scan's OwnerIndex::with_dirs also treats as owned.
            let suite = pf.join("QzxSuiteRoot");
            let nested = suite.join("UnrelatedSub");
            write(&nested.join("a.bin"), 16);
            let nested_finding = leftover(&nested, vec![]);
            let containing_apps = vec![app_with_location(
                "Suite Parent App",
                "Other Vendor",
                Some(suite.clone()),
            )];
            assert!(OwnerIndex::with_dirs(&containing_apps, &dirs)
                .owner(&nested, "UnrelatedSub")
                .is_some());
            let mut batch = CleanBatch::new();
            batch.leftover_candidates = Some(vec![leftovers::Candidate {
                path: nested.clone(),
                name: "UnrelatedSub".into(),
                place: "Program Files",
            }]);
            batch.installed_apps = Some(containing_apps);
            assert_eq!(
                authorise_id(&nested_finding, &dirs, &mut batch).unwrap_err(),
                Refused::NowInstalled("Suite Parent App".into())
            );

            // 4. Installed app matches by name (even when its InstallLocation
            //    is a broad root that own_folder ignores).
            let name_apps = vec![app_with_location(
                "QzxOwnedTarget",
                "Some Publisher",
                Some(pf.clone()),
            )];
            assert!(OwnerIndex::with_dirs(&name_apps, &dirs)
                .owner(&lo, "QzxOwnedTarget")
                .is_some());
            let mut batch = CleanBatch::new();
            batch.installed_apps = Some(name_apps);
            assert_eq!(
                authorise_id(&f, &dirs, &mut batch).unwrap_err(),
                Refused::NowInstalled("QzxOwnedTarget".into())
            );

            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn leftover_still_refused_when_app_installed_after_scan() {
            let (base, dirs, pf) = broad_root_setup("lo-installed-after-scan");
            let lo = pf.join("QzxReinstalledApp");
            write(&lo.join("data.bin"), 24);
            let f = leftover(&lo, vec![]);

            // Before reinstall: only an unrelated broad-root app exists -> allowed.
            let broad_only = vec![app_with_location(
                "Unrelated Broad Tool",
                "Other Corp",
                Some(pf.clone()),
            )];
            let mut batch = CleanBatch::new();
            batch.installed_apps = Some(broad_only.clone());
            assert!(authorise(&f, &dirs, &mut batch).is_ok());

            // After scan: the app is installed into its own folder -> refused.
            let mut after_install = broad_only;
            after_install.push(app_with_location(
                "Freshly Installed App",
                "New Vendor",
                Some(lo.clone()),
            ));
            let mut batch = CleanBatch::new();
            batch.installed_apps = Some(after_install);
            assert_eq!(
                authorise_id(&f, &dirs, &mut batch).unwrap_err(),
                Refused::NowInstalled("Freshly Installed App".into())
            );

            // End-to-end via CleanBatch::clean_logged with a Start menu shortcut
            // appearing after the scan.
            let roaming = dirs.appdata.clone().unwrap();
            let lo_roaming = roaming.join("QzxLateShortcutApp");
            write(&lo_roaming.join("cache.bin"), 16);
            let f_roaming = leftover(&lo_roaming, vec![]);
            write(
                &roaming
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("QzxLateShortcutApp.lnk"),
                1,
            );
            let log = Mutex::new(Log::default());
            let cancel = AtomicBool::new(false);
            let mut batch = CleanBatch::new();
            let err = batch
                .clean_logged(&f_roaming, &dirs, &base, &log, &cancel)
                .unwrap_err();
            assert_eq!(err, Refused::NowInstalled("QzxLateShortcutApp".into()));
            assert!(lo_roaming.join("cache.bin").exists());

            fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn leftover_authorise_with_missing_or_empty_known_dirs() {
            let (base, _, pf) = broad_root_setup("lo-empty-known-dirs");
            let lo = pf.join("QzxEmptyDirsApp");
            write(&lo.join("data.bin"), 16);
            let f = leftover(&lo, vec![]);

            // Completely empty KnownDirs: no leftover roots -> FolderChanged.
            let empty_dirs = KnownDirs::default();
            let mut batch = CleanBatch::new();
            batch.installed_apps = Some(vec![app_with_location(
                "Unrelated Broad Tool",
                "Other Corp",
                Some(pf.clone()),
            )]);
            assert_eq!(
                authorise_id(&f, &empty_dirs, &mut batch).unwrap_err(),
                Refused::FolderChanged(lo.clone())
            );

            // Partial KnownDirs (only program_files set; appdata, local_appdata,
            // programdata, program_files_x86, userprofile, windir all None):
            // broad root in program_files is still filtered out, while an app
            // owning the leftover folder itself is still refused.
            let partial_dirs = KnownDirs {
                program_files: Some(pf.clone()),
                ..KnownDirs::default()
            };
            let mut batch = CleanBatch::new();
            batch.installed_apps = Some(vec![
                app_with_location("Unrelated Broad Tool", "Other Corp", Some(pf.clone())),
                app_with_location("Parent Dir Tool", "Other Corp", Some(base.clone())),
            ]);
            assert!(authorise(&f, &partial_dirs, &mut batch).is_ok());

            let mut batch = CleanBatch::new();
            batch.installed_apps = Some(vec![app_with_location(
                "Actual Owner App",
                "Owner Corp",
                Some(lo.clone()),
            )]);
            assert_eq!(
                authorise_id(&f, &partial_dirs, &mut batch).unwrap_err(),
                Refused::NowInstalled("Actual Owner App".into())
            );

            fs::remove_dir_all(&base).unwrap();
        }
    }
}
