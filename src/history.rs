//! Opt-in history (decision 19). When you turn it on, Mopper keeps the sizes
//! it measured, per app cache, per standard folder and per drive, in one small
//! file on this PC, so a later scan can say what grew: "Zoom cache grew 6 GB
//! since Nov 27". After a cleaning it also notes how much was left, so a later
//! scan can say how much came back.
//!
//! It keeps no file or folder names. An entry's name is one of Mopper's own
//! catalog names (`rule:thumbnails`, `chromium:Google Chrome`), a standard
//! folder (`dir:downloads`) or a drive letter (`used:C:`); caches Mopper found
//! only by folder layout and app leftovers, whose names come from folders on
//! the disk, are never kept.
//!
//! Off until you turn it on: the file exists only while history is on, and
//! *Forget history* deletes it. This module is the only code that writes it,
//! and it writes nothing else (CLAUDE.md).

use crate::errors::{classify_io_error, IoContext, UserError};
use crate::model::{DirNode, Finding};
use crate::platform::{
    self, check_chain, is_reparse, is_within, pin, rel_comps, ChainError, Held, KnownDirs, PinError,
};
use std::collections::{HashMap, VecDeque};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::JoinHandle;

/// The file, in [`folder`].
pub const FILE: &str = "history.txt";
/// Written first, then renamed over [`FILE`], so a crash never leaves half a
/// file.
const TEMP: &str = "history.tmp";
const HEADER: &str = "mopper-history 1";
/// Days of sizes kept; the oldest days go first.
const KEEP_DAYS: usize = 60;
/// Nothing older than this is kept.
const KEEP_SECS: u64 = 366 * 86_400;
/// Mopper's own file stays far below this; a bigger one isn't Mopper's and
/// isn't read.
const MAX_FILE: u64 = 1 << 20;
/// Growth worth a line of its own under *What grew*.
pub const WORTH_SAYING: u64 = 100 * 1024 * 1024;

/// A calendar date (year, month, day) for a Unix time, in this PC's time zone.
pub type Cal = fn(u64) -> Option<(i32, u32, u32)>;

/// One size Mopper measured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Size {
    pub at: u64,
    pub key: String,
    /// What was measured, so only like is compared with like: the rule's
    /// definition (a later Mopper may count a cache differently), the
    /// drive's capacity, or the drive a standard folder is on.
    pub basis: u64,
    pub bytes: u64,
}

/// A cleaning, so a later scan can say how much came back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cleaned {
    pub at: u64,
    pub key: String,
    pub basis: u64,
    /// What the scan measured before cleaning.
    pub before: u64,
    /// What was left once Mopper had cleaned.
    pub left: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History {
    /// When history was turned on.
    pub since: u64,
    pub sizes: Vec<Size>,
    pub cleaned: Vec<Cleaned>,
}

/// What Mopper found where the history file would be.
#[derive(Debug, PartialEq, Eq)]
pub enum Loaded {
    /// No file: history is off.
    Off,
    On(History),
    /// A file Mopper can't read (damaged, too big, a link, or written by a
    /// newer Mopper), with why. Left exactly as it is; *Forget history*
    /// deletes it.
    Unreadable(UserError),
}

/// A size this scan measured, with what the window calls it.
#[derive(Clone, Debug)]
pub struct Current {
    pub size: Size,
    pub label: String,
    /// Index into the window's drive list.
    pub drive: usize,
}

/// What changed since an earlier scan, for one entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub key: String,
    pub label: String,
    pub drive: usize,
    /// The size then: the earliest kept, or what was left after the last
    /// cleaning if that came later.
    pub then: u64,
    pub now: u64,
    /// When `then` was measured.
    pub since: u64,
    /// `then` is what was left after Mopper cleaned it; this is what was
    /// there before.
    pub cleaned_from: Option<u64>,
}

impl Change {
    pub fn grew(&self) -> u64 {
        self.now.saturating_sub(self.then)
    }
}

/// A drive as the window has it, for [`measured`].
pub struct DriveView<'a> {
    /// "C:".
    pub letter: String,
    pub root: &'a Path,
    pub total: u64,
    pub free: u64,
    pub tree: &'a DirNode,
    /// Walked to the end, so its folder sizes are complete.
    pub scanned: bool,
}

/// What this scan couldn't keep in history for one drive because Windows
/// refused some subfolders (lower bounds are never recorded).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Skipped {
    /// Index into the window's drive list.
    pub drive: usize,
    /// Built-in standard folder labels from [`standard_folders`] skipped due
    /// to `unreadable > 0` or `denied`.
    pub folders: Vec<&'static str>,
    /// Number of catalog findings on this drive skipped due to `unreadable > 0`.
    pub findings: usize,
}

impl Skipped {
    pub fn is_empty(&self) -> bool {
        self.folders.is_empty() && self.findings == 0
    }
}

/// Complete measurements and any coverage gaps from [`measured`].
#[derive(Clone, Debug, Default)]
pub struct Measured {
    pub current: Vec<Current>,
    pub skipped: Vec<Skipped>,
}

/// Where the file lives: `%LOCALAPPDATA%\Mopper`. None when Windows gave no
/// local app data folder (Mopper then can't keep history).
pub fn folder(dirs: &KnownDirs) -> Option<PathBuf> {
    dirs.local_appdata.as_ref().map(|l| l.join("Mopper"))
}

/// What is there now. Reads only: never creates, changes or follows a link.
pub fn load(dir: &Path) -> Loaded {
    match folder_state(dir) {
        Ok(true) => {}
        Ok(false) => return Loaded::Off,
        Err(e) => return Loaded::Unreadable(e.into_user_error(IoContext::HistoryRead)),
    }
    let _pin = match pin_dir(dir) {
        Ok(Some(h)) => h,
        Ok(None) => return Loaded::Off,
        Err(e) => return Loaded::Unreadable(e.into_user_error(IoContext::HistoryRead)),
    };
    let file = match open_read_plain_file(dir, FILE) {
        Ok(Some(f)) => f,
        Ok(None) => return Loaded::Off,
        Err(e) => return Loaded::Unreadable(e.into_user_error(IoContext::HistoryRead)),
    };
    let mut bytes = Vec::new();
    if let Err(e) = file.take(MAX_FILE + 1).read_to_end(&mut bytes) {
        return Loaded::Unreadable(classify_io_error(&e, IoContext::HistoryRead));
    }
    if bytes.len() as u64 > MAX_FILE {
        return Loaded::Unreadable(UserError::plain(
            "it's far bigger than Mopper ever makes it",
        ));
    }
    let text = match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => {
            return Loaded::Unreadable(
                UserError::plain("the file isn't valid text, so it may be damaged")
                    .with_technical(e.to_string()),
            )
        }
    };
    parse(&text).map_or_else(|why| Loaded::Unreadable(UserError::plain(why)), Loaded::On)
}

/// Writes the history: a new file next to the old one, then renamed over it.
/// Creates Mopper's folder if it isn't there; never writes through a link.
pub fn save(dir: &Path, h: &History) -> Result<(), UserError> {
    save_inner(dir, h).map_err(|e| e.into_user_error(IoContext::HistorySave))
}

fn save_inner(dir: &Path, h: &History) -> Result<(), HistoryIoError> {
    if !folder_state(dir)? {
        match std::fs::create_dir(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    let _pin = pin_dir(dir)?.ok_or_else(|| moved_error(dir))?;
    verify_plain_file_if_there(dir, FILE)?;
    remove_plain_file_if_there(dir, TEMP)?;
    let tmp = dir.join(TEMP);
    // A failed create grants no ownership of the path. Never clean up a
    // file another writer created between the check and this call.
    let mut f = create_new_plain_file(&tmp)?;
    let write_res = (move || -> io::Result<()> {
        f.write_all(text(h).as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = remove_plain_file_if_there(dir, TEMP);
        return Err(e.into());
    }
    if let Err(e) = verify_plain_file_if_there(dir, FILE) {
        let _ = remove_plain_file_if_there(dir, TEMP);
        return Err(e);
    }
    std::fs::rename(&tmp, dir.join(FILE)).map_err(HistoryIoError::from)
}

/// Serialized disk job sent to [`HistoryWorker`].
#[derive(Debug)]
pub enum HistoryJob {
    Save {
        op_gen: u64,
        dir: PathBuf,
        history: History,
    },
    Forget {
        op_gen: u64,
        dir: PathBuf,
    },
    LoadOrRetrySave {
        op_gen: u64,
        dir: PathBuf,
        pending_save: Option<History>,
    },
}

/// Completed result returned by [`HistoryWorker`].
#[derive(Debug)]
pub enum HistoryResult {
    Saved {
        op_gen: u64,
        result: Result<(), UserError>,
        /// What is now on disk, when the save worked. Lets the UI show
        /// history as on when a newer, merged save of the same "Turn on"
        /// later fails after this one already created the file.
        saved: Option<History>,
    },
    Forgotten {
        op_gen: u64,
        result: Result<(), (UserError, Loaded)>,
    },
    Loaded {
        op_gen: u64,
        loaded: Loaded,
    },
    RetryUnreadable {
        op_gen: u64,
        why: UserError,
    },
}

impl HistoryResult {
    pub fn op_gen(&self) -> u64 {
        match self {
            HistoryResult::Saved { op_gen, .. }
            | HistoryResult::Forgotten { op_gen, .. }
            | HistoryResult::Loaded { op_gen, .. }
            | HistoryResult::RetryUnreadable { op_gen, .. } => *op_gen,
        }
    }
}

struct QueueState {
    queue: VecDeque<HistoryJob>,
    in_flight: bool,
    shutdown: bool,
    #[cfg(test)]
    paused: bool,
}

struct WorkerShared {
    state: Mutex<QueueState>,
    work_cv: Condvar,
    idle_cv: Condvar,
    #[cfg(test)]
    save_count: AtomicUsize,
}

/// Single-writer background thread for history persistence (`mopper-history`).
/// Lazily spawns on first job submission, coalesces consecutive queued `Save`
/// jobs, drops older queued `Save` jobs on `Forget`/`LoadOrRetrySave`, and
/// flushes the latest queued job on shutdown / `Drop`.
pub struct HistoryWorker {
    shared: Arc<WorkerShared>,
    tx: mpsc::Sender<HistoryResult>,
    rx: mpsc::Receiver<HistoryResult>,
    repaint: Arc<dyn Fn() + Send + Sync>,
    handle: Option<JoinHandle<()>>,
}

impl HistoryWorker {
    pub fn new(repaint: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            shared: Arc::new(WorkerShared {
                state: Mutex::new(QueueState {
                    queue: VecDeque::new(),
                    in_flight: false,
                    shutdown: false,
                    #[cfg(test)]
                    paused: false,
                }),
                work_cv: Condvar::new(),
                idle_cv: Condvar::new(),
                #[cfg(test)]
                save_count: AtomicUsize::new(0),
            }),
            tx,
            rx,
            repaint,
            handle: None,
        }
    }

    fn ensure_started(&mut self) -> bool {
        if self.handle.is_some() {
            return true;
        }
        let shared = Arc::clone(&self.shared);
        let tx = self.tx.clone();
        let repaint = Arc::clone(&self.repaint);
        match std::thread::Builder::new()
            .name("mopper-history".into())
            .spawn(move || worker_loop(shared, tx, repaint))
        {
            Ok(h) => {
                self.handle = Some(h);
                true
            }
            Err(_) => false,
        }
    }

    pub fn enqueue(&mut self, job: HistoryJob) {
        if !self.ensure_started() {
            let outcome = execute_job(job, &self.shared);
            let _ = self.tx.send(outcome);
            (self.repaint)();
            return;
        }
        let mut st = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        match &job {
            HistoryJob::Save { .. } => {
                if matches!(st.queue.back(), Some(HistoryJob::Save { .. })) {
                    st.queue.pop_back();
                }
                st.queue.push_back(job);
            }
            HistoryJob::Forget { .. } | HistoryJob::LoadOrRetrySave { .. } => {
                st.queue.retain(|j| !matches!(j, HistoryJob::Save { .. }));
                st.queue.push_back(job);
            }
        }
        self.shared.work_cv.notify_one();
    }

    pub fn try_recv(&self) -> Option<HistoryResult> {
        self.rx.try_recv().ok()
    }

    /// Signals shutdown, drains any in-flight and queued jobs, and joins the
    /// worker thread. Safe to call multiple times.
    pub fn shutdown(&mut self) {
        if let Some(handle) = self.handle.take() {
            {
                let mut st = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
                #[cfg(test)]
                {
                    st.paused = false;
                }
                st.shutdown = true;
                self.shared.work_cv.notify_all();
            }
            let _ = handle.join();
        }
    }

    #[cfg(test)]
    pub fn flush(&self) {
        if self.handle.is_none() {
            return;
        }
        let mut st = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        while !st.queue.is_empty() || st.in_flight {
            st = self
                .shared
                .idle_cv
                .wait(st)
                .unwrap_or_else(|p| p.into_inner());
        }
    }

    #[cfg(test)]
    pub fn save_count(&self) -> usize {
        self.shared.save_count.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub fn set_paused(&self, paused: bool) {
        let mut st = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        st.paused = paused;
        if !paused {
            self.shared.work_cv.notify_all();
        }
    }
}

impl Drop for HistoryWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn worker_loop(
    shared: Arc<WorkerShared>,
    tx: mpsc::Sender<HistoryResult>,
    repaint: Arc<dyn Fn() + Send + Sync>,
) {
    loop {
        let job = {
            let mut st = shared.state.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                #[cfg(test)]
                if st.paused && !st.shutdown {
                    st = shared.work_cv.wait(st).unwrap_or_else(|p| p.into_inner());
                    continue;
                }
                if let Some(j) = st.queue.pop_front() {
                    st.in_flight = true;
                    break j;
                }
                if st.shutdown {
                    return;
                }
                st = shared.work_cv.wait(st).unwrap_or_else(|p| p.into_inner());
            }
        };
        let outcome = execute_job(job, &shared);
        let _ = tx.send(outcome);
        (repaint)();
        {
            let mut st = shared.state.lock().unwrap_or_else(|p| p.into_inner());
            st.in_flight = false;
            if st.queue.is_empty() {
                shared.idle_cv.notify_all();
            }
        }
    }
}

fn execute_job(job: HistoryJob, shared: &WorkerShared) -> HistoryResult {
    let _ = shared;
    match job {
        HistoryJob::Save {
            op_gen,
            dir,
            history,
        } => {
            #[cfg(test)]
            shared.save_count.fetch_add(1, Ordering::SeqCst);
            let result = save(&dir, &history);
            HistoryResult::Saved {
                op_gen,
                saved: result.is_ok().then_some(history),
                result,
            }
        }
        HistoryJob::Forget { op_gen, dir } => {
            let result = match forget(&dir) {
                Ok(()) => Ok(()),
                Err(e) => Err((e, load(&dir))),
            };
            HistoryResult::Forgotten { op_gen, result }
        }
        HistoryJob::LoadOrRetrySave {
            op_gen,
            dir,
            pending_save,
        } => {
            let loaded = load(&dir);
            if let Some(history) = pending_save {
                if let Loaded::Unreadable(why) = loaded {
                    HistoryResult::RetryUnreadable { op_gen, why }
                } else {
                    #[cfg(test)]
                    shared.save_count.fetch_add(1, Ordering::SeqCst);
                    let result = save(&dir, &history);
                    HistoryResult::Saved {
                        op_gen,
                        saved: result.is_ok().then_some(history),
                        result,
                    }
                }
            } else {
                HistoryResult::Loaded { op_gen, loaded }
            }
        }
    }
}

/// *Forget history*: deletes the file (and Mopper's folder, if nothing else
/// is in it). History is off afterwards.
pub fn forget(dir: &Path) -> Result<(), UserError> {
    forget_inner(dir).map_err(|e| e.into_user_error(IoContext::HistoryDelete))
}

fn forget_inner(dir: &Path) -> Result<(), HistoryIoError> {
    if !folder_state(dir)? {
        return Ok(());
    }
    // Hold the pinned directory handle only while deleting the files; dropping
    // it before `remove_dir` lets Windows remove the empty folder cleanly.
    {
        let Some(_pin) = pin_dir(dir)? else {
            return Ok(());
        };
        remove_plain_file_if_there(dir, FILE)?;
        remove_plain_file_if_there(dir, TEMP)?;
    }
    // Only succeeds if the folder is empty: anything else in it stays.
    let _ = std::fs::remove_dir(dir);
    Ok(())
}

/// Internal history I/O error distinguishing plain-English safety-guard
/// refusals (which must not duplicate their message into `technical`) from
/// raw OS errors (which are classified into plain-English copy + `technical`).
#[derive(Debug)]
enum HistoryIoError {
    Guard(String),
    Io(io::Error),
}

impl From<io::Error> for HistoryIoError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl HistoryIoError {
    fn into_user_error(self, ctx: IoContext) -> UserError {
        match self {
            Self::Guard(msg) => UserError::plain(msg),
            Self::Io(e) => classify_io_error(&e, ctx),
        }
    }
}

fn linked_error(dir: &Path) -> HistoryIoError {
    HistoryIoError::Guard(format!(
        "{} is reached through a link (a junction or symbolic link), so Mopper doesn't read or write history there. This can be a deliberate setup, such as AppData moved to another drive",
        dir.display()
    ))
}

fn moved_error(dir: &Path) -> HistoryIoError {
    HistoryIoError::Guard(format!(
        "{} changed or moved while Mopper was checking it",
        dir.display()
    ))
}

fn linked_or_moved(dir: &Path) -> HistoryIoError {
    match check_chain(dir) {
        Err(ChainError::Linked) => linked_error(dir),
        _ => moved_error(dir),
    }
}

/// Whether Mopper's folder is there. Validates every ancestor component from
/// the drive/root down: an error if anything other than plain folders is in
/// the way, since Mopper never reads or writes through a link.
fn folder_state(dir: &Path) -> Result<bool, HistoryIoError> {
    if dir
        .components()
        .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
    {
        return Err(HistoryIoError::Guard(format!(
            "{} isn't a plain folder path",
            dir.display()
        )));
    }
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        match check_chain(parent) {
            Ok(()) => {}
            Err(ChainError::Linked) => return Err(linked_error(dir)),
            Err(ChainError::NotFound) => return Ok(false),
            Err(ChainError::NotDir) => {
                return Err(HistoryIoError::Guard(format!(
                    "{} isn't a folder",
                    parent.display()
                )))
            }
            Err(ChainError::Invalid) => {
                return Err(HistoryIoError::Guard(format!(
                    "{} isn't a plain folder path",
                    dir.display()
                )))
            }
            Err(ChainError::Io(e)) => return Err(HistoryIoError::Io(e)),
        }
    }
    match std::fs::symlink_metadata(dir) {
        Ok(m) if is_reparse(&m) => Err(linked_error(dir)),
        Ok(m) if m.file_type().is_dir() => Ok(true),
        Ok(_) => Err(HistoryIoError::Guard(format!(
            "{} isn't a folder",
            dir.display()
        ))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(HistoryIoError::Io(e)),
    }
}

/// Pins `dir` and re-checks its ancestor chain while held. Returns `Ok(None)`
/// if `dir` disappeared before it could be pinned.
fn pin_dir(dir: &Path) -> Result<Option<Held>, HistoryIoError> {
    let held = match pin(dir) {
        Ok(h) => h,
        Err(PinError::Open(e)) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(PinError::Open(e)) => return Err(HistoryIoError::Io(e)),
        Err(PinError::Moved) => return Err(linked_or_moved(dir)),
    };
    match check_chain(dir) {
        Ok(()) => Ok(Some(held)),
        Err(ChainError::Linked) => Err(linked_error(dir)),
        Err(_) => Err(moved_error(dir)),
    }
}

/// Opens `dir/name` for reading without following links and verifies through
/// the open handle that it is a plain file directly in `dir` within `MAX_FILE`.
#[cfg(windows)]
fn open_read_plain_file(dir: &Path, name: &str) -> Result<Option<std::fs::File>, HistoryIoError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_READ,
    };
    let path = dir.join(name);
    let file = match std::fs::OpenOptions::new()
        .access_mode(FILE_GENERIC_READ)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(HistoryIoError::Io(e)),
    };
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.file_attributes() & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0
    {
        return Err(HistoryIoError::Guard("it isn't a plain file".into()));
    }
    match platform::final_path(file.as_raw_handle()) {
        Some(real)
            if platform::norm(&real) == platform::norm(&platform::long_path(dir).join(name)) => {}
        _ => {
            return Err(HistoryIoError::Guard(
                "it moved while Mopper was checking it".into(),
            ))
        }
    }
    if meta.len() > MAX_FILE {
        return Err(HistoryIoError::Guard(
            "it's far bigger than Mopper ever makes it".into(),
        ));
    }
    Ok(Some(file))
}

#[cfg(not(windows))]
fn open_read_plain_file(dir: &Path, name: &str) -> Result<Option<std::fs::File>, HistoryIoError> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = dir.join(name);
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(HistoryIoError::Guard("it isn't a plain file".into()))
        }
        Err(e) => return Err(HistoryIoError::Io(e)),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(HistoryIoError::Guard("it isn't a plain file".into()));
    }
    if meta.len() > MAX_FILE {
        return Err(HistoryIoError::Guard(
            "it's far bigger than Mopper ever makes it".into(),
        ));
    }
    Ok(Some(file))
}

#[cfg(windows)]
fn create_new_plain_file(path: &Path) -> io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(not(windows))]
fn create_new_plain_file(path: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

/// Verifies that `dir/name`, if present, is a plain file (not a link,
/// reparse point, or directory) and resolves directly inside `dir`.
#[cfg(windows)]
fn verify_plain_file_if_there(dir: &Path, name: &str) -> Result<(), HistoryIoError> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let path = dir.join(name);
    let file = match std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(HistoryIoError::Io(e)),
    };
    let h = file.as_raw_handle();
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(h as _, &mut info) } == 0 {
        return Err(HistoryIoError::Io(io::Error::last_os_error()));
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(HistoryIoError::Guard(format!(
            "{} is a link, and Mopper doesn't read or write through links",
            path.display()
        )));
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        return Err(HistoryIoError::Guard(format!(
            "{} isn't a plain file",
            path.display()
        )));
    }
    match platform::final_path(h) {
        Some(real)
            if platform::norm(&real) == platform::norm(&platform::long_path(dir).join(name)) =>
        {
            Ok(())
        }
        _ => Err(HistoryIoError::Guard(
            "it moved while Mopper was checking it".into(),
        )),
    }
}

#[cfg(not(windows))]
fn verify_plain_file_if_there(dir: &Path, name: &str) -> Result<(), HistoryIoError> {
    let path = dir.join(name);
    match std::fs::symlink_metadata(&path) {
        Ok(m) if is_reparse(&m) => Err(HistoryIoError::Guard(format!(
            "{} is a link, and Mopper doesn't read or write through links",
            path.display()
        ))),
        Ok(m) if !m.file_type().is_file() => Err(HistoryIoError::Guard(format!(
            "{} isn't a plain file",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(HistoryIoError::Io(e)),
    }
}

/// Removes `dir/name` if it exists and is a plain file. On Windows, opens
/// without following reparse points, checks handle attributes and final path,
/// and deletes through that handle (matching `clean::remove_checked`).
#[cfg(windows)]
fn remove_plain_file_if_there(dir: &Path, name: &str) -> Result<(), HistoryIoError> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileDispositionInfo, FileDispositionInfoEx, GetFileInformationByHandle,
        SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_FLAG_DELETE,
        FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, SYNCHRONIZE,
    };
    let path = dir.join(name);
    let file = match std::fs::OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(HistoryIoError::Io(e)),
    };
    let h = file.as_raw_handle();
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(h as _, &mut info) } == 0 {
        return Err(HistoryIoError::Io(io::Error::last_os_error()));
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(HistoryIoError::Guard(format!(
            "{} is a link, and Mopper doesn't touch links",
            path.display()
        )));
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        return Err(HistoryIoError::Guard(format!(
            "{} isn't a plain file",
            path.display()
        )));
    }
    match platform::final_path(h) {
        Some(real)
            if platform::norm(&real) == platform::norm(&platform::long_path(dir).join(name)) => {}
        _ => {
            return Err(HistoryIoError::Guard(
                "it moved while Mopper was checking it".into(),
            ))
        }
    }
    let ex = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    };
    let ok = unsafe {
        SetFileInformationByHandle(
            h as _,
            FileDispositionInfoEx,
            &ex as *const _ as *const _,
            std::mem::size_of_val(&ex) as u32,
        )
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(1 | 50 | 87)) {
            return Err(HistoryIoError::Io(err));
        }
        let old = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        if unsafe {
            SetFileInformationByHandle(
                h as _,
                FileDispositionInfo,
                &old as *const _ as *const _,
                std::mem::size_of_val(&old) as u32,
            )
        } == 0
        {
            return Err(HistoryIoError::Io(io::Error::last_os_error()));
        }
    }
    drop(file);
    Ok(())
}

#[cfg(not(windows))]
fn remove_plain_file_if_there(dir: &Path, name: &str) -> Result<(), HistoryIoError> {
    verify_plain_file_if_there(dir, name)?;
    match std::fs::remove_file(dir.join(name)) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(HistoryIoError::Io(e)),
        _ => Ok(()),
    }
}

/// Names never hold a tab or a line break, so each entry stays one line.
fn valid_key(k: &str) -> bool {
    !k.is_empty() && !k.contains(['\t', '\n', '\r'])
}

fn parse(text: &str) -> Result<History, String> {
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return Err("it was written by a newer Mopper, or it's damaged".into());
    }
    let mut h = History::default();
    for line in lines {
        let f: Vec<&str> = line.split('\t').collect();
        let num = |i: usize| f.get(i).and_then(|s| s.parse::<u64>().ok());
        match (f[0], f.len()) {
            ("on", 2) => {
                if let Some(t) = num(1) {
                    h.since = t;
                }
            }
            ("s", 5) => {
                if let (Some(at), Some(basis), Some(bytes)) = (num(1), num(2), num(3)) {
                    if valid_key(f[4]) {
                        h.sizes.push(Size {
                            at,
                            key: f[4].into(),
                            basis,
                            bytes,
                        });
                    }
                }
            }
            ("c", 6) => {
                if let (Some(at), Some(basis), Some(before), Some(left)) =
                    (num(1), num(2), num(3), num(4))
                {
                    if valid_key(f[5]) {
                        h.cleaned.push(Cleaned {
                            at,
                            key: f[5].into(),
                            basis,
                            before,
                            left,
                        });
                    }
                }
            }
            // A line this Mopper doesn't know is skipped (and not written
            // back): the header's version guards real format changes.
            _ => {}
        }
    }
    Ok(h)
}

fn text(h: &History) -> String {
    let mut s = format!("{HEADER}\non\t{}\n", h.since);
    for x in h.sizes.iter().filter(|x| valid_key(&x.key)) {
        s.push_str(&format!(
            "s\t{}\t{}\t{}\t{}\n",
            x.at, x.basis, x.bytes, x.key
        ));
    }
    for c in h.cleaned.iter().filter(|c| valid_key(&c.key)) {
        s.push_str(&format!(
            "c\t{}\t{}\t{}\t{}\t{}\n",
            c.at, c.basis, c.before, c.left, c.key
        ));
    }
    s
}

/// Days since 1970-01-01 for a calendar date (proleptic Gregorian).
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y as i64 - 1 } else { y as i64 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The calendar date in UTC, for tests and as a fallback.
pub fn utc_date(unix: u64) -> Option<(i32, u32, u32)> {
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = (yoe + era * 400 + i64::from(m <= 2)) as i32;
    Some((y, m, d))
}

/// The calendar date on this PC.
pub fn local_date(unix: u64) -> Option<(i32, u32, u32)> {
    platform::local_date(unix).or_else(|| utc_date(unix))
}

/// Calendar days, worked out once per distinct time (a scan's entries
/// share one).
struct Days {
    cal: Cal,
    memo: HashMap<u64, i64>,
}

impl Days {
    fn new(cal: Cal) -> Self {
        Days {
            cal,
            memo: HashMap::new(),
        }
    }
    fn of(&mut self, at: u64) -> i64 {
        let cal = self.cal;
        *self.memo.entry(at).or_insert_with(|| {
            cal(at).map_or((at / 86_400) as i64, |(y, m, d)| days_from_civil(y, m, d))
        })
    }
}

/// "Nov 27", or "Nov 27, 2025" when it isn't this year.
pub fn date_text(at: u64, now: u64, cal: Cal) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let Some((y, m, d)) = cal(at) else {
        return "an earlier day".into();
    };
    let month = MONTHS[(m.clamp(1, 12) - 1) as usize];
    if cal(now).is_some_and(|n| n.0 == y) {
        format!("{month} {d}")
    } else {
        format!("{month} {d}, {y}")
    }
}

impl History {
    pub fn new(now: u64) -> Self {
        History {
            since: now,
            ..Default::default()
        }
    }

    /// Adds this scan's sizes. A size measured earlier the same day is
    /// replaced, so scanning twice a day keeps one entry.
    pub fn record(&mut self, now: u64, cal: Cal, items: impl IntoIterator<Item = Size>) {
        let mut days = Days::new(cal);
        let today = days.of(now);
        for s in items {
            if !valid_key(&s.key) {
                continue;
            }
            self.sizes
                .retain(|o| !(o.key == s.key && days.of(o.at) == today));
            self.sizes.push(Size { at: now, ..s });
        }
        self.prune(now, &mut days);
    }

    /// Notes a cleaning (one per entry per day: the last).
    pub fn record_cleaned(&mut self, now: u64, cal: Cal, c: Cleaned) {
        if !valid_key(&c.key) {
            return;
        }
        let mut days = Days::new(cal);
        let today = days.of(now);
        self.cleaned
            .retain(|o| !(o.key == c.key && days.of(o.at) == today));
        self.cleaned.push(Cleaned { at: now, ..c });
        self.prune(now, &mut days);
    }

    /// Number of distinct calendar days currently stored in this history.
    pub fn saved_days(&self, cal: Cal) -> usize {
        let mut days = Days::new(cal);
        let mut ds: Vec<i64> = self
            .sizes
            .iter()
            .map(|s| s.at)
            .chain(self.cleaned.iter().map(|c| c.at))
            .map(|at| days.of(at))
            .collect();
        ds.sort_unstable();
        ds.dedup();
        ds.len()
    }

    fn prune(&mut self, now: u64, days: &mut Days) {
        // Entries "from the future" mean the clock was wrong when they were
        // written; they could never be compared, so they go.
        let keep =
            |at: u64| at.saturating_add(KEEP_SECS) >= now && at <= now.saturating_add(86_400);
        self.sizes.retain(|s| keep(s.at));
        self.cleaned.retain(|c| keep(c.at));
        let mut ds: Vec<i64> = self.sizes.iter().map(|s| days.of(s.at)).collect();
        ds.sort_unstable();
        ds.dedup();
        if ds.len() > KEEP_DAYS {
            let first = ds[ds.len() - KEEP_DAYS];
            self.sizes.retain(|s| days.of(s.at) >= first);
            self.cleaned.retain(|c| days.of(c.at) >= first);
        }
    }

    /// What changed for each of this scan's sizes, compared with the same
    /// measurement on an earlier day: the earliest kept, or what was left
    /// after the last cleaning if that came later. Biggest growth first.
    /// Entries with nothing to compare with are left out.
    pub fn changes(&self, current: &[Current], now: u64, cal: Cal) -> Vec<Change> {
        let mut days = Days::new(cal);
        let today = days.of(now);
        let mut out = Vec::new();
        for c in current {
            let k = &c.size;
            let first = self
                .sizes
                .iter()
                .filter(|s| s.key == k.key && s.basis == k.basis && days.of(s.at) < today)
                .min_by_key(|s| s.at);
            let clean = self
                .cleaned
                .iter()
                .filter(|x| x.key == k.key && x.basis == k.basis && days.of(x.at) < today)
                .max_by_key(|x| x.at);
            let (then, since, cleaned_from) = match (first, clean) {
                (f, Some(cl)) if f.is_none_or(|f| cl.at >= f.at) => {
                    (cl.left, cl.at, Some(cl.before))
                }
                (Some(f), _) => (f.bytes, f.at, None),
                _ => continue,
            };
            out.push(Change {
                key: k.key.clone(),
                label: c.label.clone(),
                drive: c.drive,
                then,
                now: k.bytes,
                since,
                cleaned_from,
            });
        }
        out.sort_by(|a, b| b.grew().cmp(&a.grew()).then(b.now.cmp(&a.now)));
        out
    }
}

/// 64-bit FNV-1a: stable across Rust versions, unlike the standard hasher.
fn fnv(parts: &[&str]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for b in p.bytes().chain([0u8]) {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// The history name of a finding and what it measured, when history may
/// keep it: findings from Mopper's catalog only. Leftovers and caches known
/// only by folder layout are named after folders, so they're never kept.
pub fn key_of(f: &Finding) -> Option<(String, u64)> {
    let id = f.rule?;
    let r = crate::rules::by_id(id)?;
    if id == "chromium" {
        let mut parts = vec!["chromium"];
        parts.extend(crate::rules::CHROMIUM_CACHE_DIRS);
        return Some((format!("chromium:{}", f.app), fnv(&parts)));
    }
    if r.patterns.is_empty() {
        return None;
    }
    let age = r.min_age_days.to_string();
    let mut parts = vec![id, age.as_str()];
    parts.extend(r.patterns);
    parts.push("|");
    parts.extend(r.only_files);
    Some((format!("rule:{id}"), fnv(&parts)))
}

/// Standard folders history keeps a size for: (name, what the window calls
/// it, where it is).
fn standard_folders(dirs: &KnownDirs) -> Vec<(&'static str, &'static str, PathBuf)> {
    let entries = [
        ("downloads", "Your Downloads folder", &dirs.downloads),
        ("desktop", "Your Desktop", &dirs.desktop),
        ("documents", "Your Documents folder", &dirs.documents),
        ("pictures", "Your Pictures folder", &dirs.pictures),
        ("videos", "Your Videos folder", &dirs.videos),
        ("music", "Your Music folder", &dirs.music),
        (
            "appdata-local",
            "Apps' data (AppData\\Local)",
            &dirs.local_appdata,
        ),
        (
            "appdata-roaming",
            "Apps' settings (AppData\\Roaming)",
            &dirs.appdata,
        ),
        ("programdata", "ProgramData", &dirs.programdata),
        ("program-files", "Program Files", &dirs.program_files),
        (
            "program-files-x86",
            "Program Files (x86)",
            &dirs.program_files_x86,
        ),
        ("windows", "Windows folder", &dirs.windir),
    ];
    entries
        .into_iter()
        .filter_map(|(k, label, p)| p.as_ref().map(|p| (k, label, p.clone())))
        .collect()
}

/// Set in a standard folder's basis when Windows keeps that personal folder
/// somewhere other than `%USERPROFILE%\<name>` (e.g. OneDrive). Sizes kept
/// before Mopper read Known Folders measured the profile folder, so a moved
/// folder starts afresh instead of comparing with a different folder.
const MOVED_FOLDER: u64 = 1 << 8;

/// Whether personal folder `k` at `path` is somewhere other than its
/// default place in the user profile. Other standard folders never move.
fn moved_from_profile(k: &str, path: &Path, dirs: &KnownDirs) -> bool {
    let sub = match k {
        "downloads" => "Downloads",
        "desktop" => "Desktop",
        "documents" => "Documents",
        "pictures" => "Pictures",
        "videos" => "Videos",
        "music" => "Music",
        _ => return false,
    };
    dirs.userprofile
        .as_ref()
        .is_none_or(|home| platform::norm(&home.join(sub)) != platform::norm(path))
}

/// A drive letter like "C:", never a folder name (the Linux dev build
/// scans folders).
fn drive_letter(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// The sizes this scan measured that history keeps: catalog findings and,
/// for each drive in `drives_to_keep` that was walked to the end, its used
/// space and standard folders. Only complete measurements: a size with an
/// unreadable folder inside is a lower bound, and comparing lower bounds
/// would call newly readable bytes growth. Also returns any skipped standard
/// folder labels and skipped catalog finding counts per drive.
pub fn measured(
    findings: Option<&[Finding]>,
    drives: &[DriveView],
    drives_to_keep: &[usize],
    dirs: &KnownDirs,
    now: u64,
) -> Measured {
    let mut out = Vec::new();
    let mut skipped: Vec<Skipped> = Vec::new();
    let mut skipped_keys: Vec<String> = Vec::new();
    fn skipped_for(skipped: &mut Vec<Skipped>, drive: usize) -> &mut Skipped {
        if let Some(pos) = skipped.iter().position(|s| s.drive == drive) {
            &mut skipped[pos]
        } else {
            skipped.push(Skipped {
                drive,
                ..Default::default()
            });
            skipped.last_mut().unwrap()
        }
    }
    let drive_of = |p: &Path| {
        drives
            .iter()
            .position(|d| is_within(p, d.root))
            .unwrap_or(0)
    };
    for f in findings.unwrap_or_default() {
        if let Some((key, basis)) = key_of(f) {
            let drive = f.paths.first().map(|p| drive_of(p)).unwrap_or(0);
            if f.unreadable > 0 {
                if !out.iter().any(|c: &Current| c.size.key == key) && !skipped_keys.contains(&key)
                {
                    skipped_keys.push(key);
                    skipped_for(&mut skipped, drive).findings += 1;
                }
                continue;
            }
            if out.iter().any(|c: &Current| c.size.key == key) {
                continue;
            }
            out.push(Current {
                size: Size {
                    at: now,
                    key,
                    basis,
                    bytes: f.bytes,
                },
                label: f.title.clone(),
                drive,
            });
        }
    }
    let folders = standard_folders(dirs);
    for &i in drives_to_keep {
        let Some(d) = drives.get(i) else { continue };
        if !d.scanned || !drive_letter(&d.letter) {
            continue;
        }
        let basis = d.letter.as_bytes()[0].to_ascii_uppercase() as u64;
        out.push(Current {
            size: Size {
                at: now,
                key: format!("used:{}", d.letter),
                basis: d.total,
                bytes: d.total.saturating_sub(d.free),
            },
            label: format!("Used space on {}", d.letter),
            drive: i,
        });
        for (k, label, path) in &folders {
            if !is_within(path, d.root) {
                continue;
            }
            let mut node = Some(d.tree);
            for part in rel_comps(path, d.root) {
                node = node.and_then(|n| n.child(&part));
            }
            // Under 1 MB folders are folded into their parent, so a missing
            // folder has no size of its own to keep.
            if let Some(n) = node {
                if n.unreadable == 0 && !n.denied {
                    out.push(Current {
                        size: Size {
                            at: now,
                            key: format!("dir:{k}"),
                            basis: if moved_from_profile(k, path, dirs) {
                                basis | MOVED_FOLDER
                            } else {
                                basis
                            },
                            bytes: n.bytes,
                        },
                        label: (*label).into(),
                        drive: i,
                    });
                } else {
                    let s = skipped_for(&mut skipped, i);
                    if !s.folders.contains(label) {
                        s.folders.push(*label);
                    }
                }
            }
        }
    }
    skipped.retain(|s| !s.is_empty());
    Measured {
        current: out,
        skipped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 86_400;
    /// Noon UTC, so whole days either side stay on their own dates.
    const NOW: u64 = 20_000 * DAY + DAY / 2;

    fn size(at: u64, key: &str, bytes: u64) -> Size {
        Size {
            at,
            key: key.into(),
            basis: 7,
            bytes,
        }
    }
    fn cur(key: &str, bytes: u64) -> Current {
        Current {
            size: size(NOW, key, bytes),
            label: key.into(),
            drive: 0,
        }
    }

    #[test]
    fn dates_round_trip_and_read_well() {
        for t in [0, 951_782_400, 1_709_164_800, NOW, 4_102_444_800] {
            let (y, m, d) = utc_date(t).unwrap();
            assert_eq!(days_from_civil(y, m, d), (t / DAY) as i64, "{t}");
        }
        assert_eq!(utc_date(1_764_201_600), Some((2025, 11, 27)));
        assert_eq!(
            date_text(1_764_201_600, 1_764_201_600 + 10 * DAY, utc_date),
            "Nov 27"
        );
        assert_eq!(
            date_text(1_764_201_600, 1_764_201_600 + 60 * DAY, utc_date),
            "Nov 27, 2025"
        );
    }

    #[test]
    fn grew_since_the_earliest_day_or_since_the_last_cleaning() {
        let mut h = History::new(NOW - 30 * DAY);
        h.record(NOW - 20 * DAY, utc_date, [size(0, "rule:zoom", 1 << 30)]);
        h.record(
            NOW - 10 * DAY,
            utc_date,
            [size(0, "rule:zoom", 4 << 30), size(0, "used:C:", 100 << 30)],
        );
        let ch = h.changes(
            &[
                cur("rule:zoom", 7 << 30),
                cur("used:C:", 90 << 30),
                cur("rule:new", 5),
            ],
            NOW,
            utc_date,
        );
        // Earliest day kept, biggest growth first; nothing earlier to compare
        // a new entry with.
        assert_eq!(ch.len(), 2);
        assert_eq!(
            (ch[0].key.as_str(), ch[0].then, ch[0].since, ch[0].grew()),
            ("rule:zoom", 1 << 30, NOW - 20 * DAY, 6 << 30)
        );
        assert_eq!((ch[1].key.as_str(), ch[1].grew()), ("used:C:", 0));

        // A cleaning after the earliest size becomes the starting point.
        h.record_cleaned(
            NOW - 5 * DAY,
            utc_date,
            Cleaned {
                at: 0,
                key: "rule:zoom".into(),
                basis: 7,
                before: 5 << 30,
                left: 1 << 20,
            },
        );
        let ch = h.changes(&[cur("rule:zoom", 2 << 30)], NOW, utc_date);
        assert_eq!(
            (ch[0].then, ch[0].since, ch[0].cleaned_from),
            (1 << 20, NOW - 5 * DAY, Some(5 << 30))
        );
    }

    #[test]
    fn only_like_is_compared_with_like_and_never_with_today() {
        let mut h = History::new(NOW);
        h.record(NOW - 3 * DAY, utc_date, [size(0, "rule:a", 1)]);
        h.record(NOW - 60, utc_date, [size(0, "rule:b", 1)]);
        let mut other = cur("rule:a", 9);
        other.size.basis = 8;
        // Another basis (the rule counts differently now): not compared.
        // Measured earlier today: not compared either.
        assert!(h
            .changes(&[other, cur("rule:b", 9)], NOW, utc_date)
            .is_empty());
        // Same day again: replaced, not added.
        h.record(NOW, utc_date, [size(0, "rule:b", 2)]);
        assert_eq!(h.sizes.iter().filter(|s| s.key == "rule:b").count(), 1);
    }

    #[test]
    fn keeps_sixty_days_and_drops_the_oldest() {
        let mut h = History::new(0);
        for k in 0..70 {
            h.record(NOW - (69 - k) * DAY, utc_date, [size(0, "rule:a", k)]);
        }
        assert_eq!(h.sizes.len(), KEEP_DAYS);
        assert_eq!(h.sizes.iter().map(|s| s.at).min(), Some(NOW - 59 * DAY));
        // A year-old entry and one from the future go too.
        h.sizes.push(size(NOW - 400 * DAY, "rule:b", 1));
        h.sizes.push(size(NOW + 3 * DAY, "rule:b", 1));
        h.record(NOW, utc_date, []);
        assert!(h.sizes.iter().all(|s| s.key == "rule:a"));
    }

    #[test]
    fn the_file_round_trips_and_forget_deletes_only_mopper_s_file() {
        let base = std::env::temp_dir().join(format!("mopper-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let dir = base.join("Mopper");
        assert_eq!(load(&dir), Loaded::Off);
        let mut h = History::new(NOW);
        h.record(
            NOW,
            utc_date,
            [
                size(0, "chromium:Google Chrome", 123),
                size(0, "bad\tkey", 1),
            ],
        );
        h.record_cleaned(
            NOW,
            utc_date,
            Cleaned {
                at: 0,
                key: "rule:a".into(),
                basis: 1,
                before: 9,
                left: 2,
            },
        );
        save(&dir, &h).unwrap();
        // The bad name never reaches the file.
        h.sizes.retain(|s| valid_key(&s.key));
        assert_eq!(load(&dir), Loaded::On(h.clone()));
        let text = std::fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(text.starts_with("mopper-history 1\non\t"), "{text}");
        assert!(!dir.join(TEMP).exists());

        // A file from a newer Mopper is left alone.
        std::fs::write(dir.join(FILE), "mopper-history 2\n").unwrap();
        assert!(matches!(load(&dir), Loaded::Unreadable(_)));

        // Forget: the file and the empty folder go; with another file in the
        // folder, only Mopper's file goes.
        std::fs::write(dir.join("keep.txt"), "x").unwrap();
        forget(&dir).unwrap();
        assert!(!dir.join(FILE).exists() && dir.join("keep.txt").exists());
        std::fs::remove_file(dir.join("keep.txt")).unwrap();
        forget(&dir).unwrap();
        assert!(!dir.exists());
        assert_eq!(load(&dir), Loaded::Off);

        // Files exceeding MAX_FILE are refused by load, deleted by forget, and
        // overwritten cleanly by save.
        std::fs::create_dir_all(&dir).unwrap();
        let big = vec![b'x'; (MAX_FILE + 1) as usize];
        std::fs::write(dir.join(FILE), &big).unwrap();
        assert!(matches!(load(&dir), Loaded::Unreadable(ref why) if why.contains("bigger")));
        forget(&dir).unwrap();
        assert!(!dir.exists());
        assert_eq!(load(&dir), Loaded::Off);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(FILE), &big).unwrap();
        save(&dir, &h).unwrap();
        assert_eq!(load(&dir), Loaded::On(h.clone()));
        forget(&dir).unwrap();
        assert!(!dir.exists());

        // Never through a link (leaf folder, ancestor folder, or history.txt).
        #[cfg(unix)]
        {
            let elsewhere = base.join("elsewhere");
            std::fs::create_dir(&elsewhere).unwrap();
            std::os::unix::fs::symlink(&elsewhere, &dir).unwrap();
            assert!(save(&dir, &h).is_err());
            assert!(forget(&dir).is_err());
            assert!(matches!(load(&dir), Loaded::Unreadable(ref why) if why.contains("link")));
            assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
            std::fs::remove_file(&dir).unwrap();

            // Symlinked ancestor directory (e.g. redirected %LOCALAPPDATA%).
            let real_appdata = base.join("real-appdata");
            std::fs::create_dir_all(real_appdata.join("Mopper")).unwrap();
            std::fs::write(real_appdata.join("Mopper").join(FILE), super::text(&h)).unwrap();
            let link_appdata = base.join("link-appdata");
            std::os::unix::fs::symlink(&real_appdata, &link_appdata).unwrap();
            let linked_dir = link_appdata.join("Mopper");
            assert!(
                matches!(load(&linked_dir), Loaded::Unreadable(ref why) if why.contains("link"))
            );
            assert!(save(&linked_dir, &h).is_err());
            assert!(forget(&linked_dir).is_err());
            assert!(real_appdata.join("Mopper").join(FILE).exists());
            // Also when the leaf Mopper folder does not exist under the linked ancestor.
            let linked_missing = link_appdata.join("MopperNew");
            assert!(
                matches!(load(&linked_missing), Loaded::Unreadable(ref why) if why.contains("link"))
            );
            assert!(save(&linked_missing, &h).is_err());
            assert!(forget(&linked_missing).is_err());
            assert!(!real_appdata.join("MopperNew").exists());

            // Symlinked history.txt file.
            std::fs::create_dir(&dir).unwrap();
            let target = elsewhere.join("secret.txt");
            std::fs::write(&target, super::text(&h)).unwrap();
            std::os::unix::fs::symlink(&target, dir.join(FILE)).unwrap();
            assert!(matches!(load(&dir), Loaded::Unreadable(_)));
            assert!(save(&dir, &h).is_err());
            assert!(!dir.join(TEMP).exists());
            assert!(forget(&dir).is_err());
            assert!(target.exists());
            assert!(std::fs::symlink_metadata(dir.join(FILE))
                .unwrap()
                .file_type()
                .is_symlink());
            std::fs::remove_file(dir.join(FILE)).unwrap();
            std::fs::remove_dir(&dir).unwrap();
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn keeps_no_names_from_the_disk() {
        use crate::model::{Action, Confidence, Group, Scope};
        let f = |rule: &'static str, app: &str, title: &str| Finding {
            group: Group::CachesTemp,
            title: title.into(),
            app: app.into(),
            paths: vec![PathBuf::from("/x")],
            bytes: 5,
            files: 1,
            newest: 0,
            confidence: Confidence::Verified,
            action: Action::DeleteNow,
            consequence: String::new(),
            evidence: vec![],
            personal: vec![],
            inside: vec![],
            preselect: true,
            rebuilt: true,
            rule: Some(rule),
            scope: Scope::default(),
            seen: vec![],
            measured_at: 0,
            unreadable: 0,
            exclude: vec![],
            denied: vec![],
            left_by: None,
        };
        assert_eq!(
            key_of(&f("thumbnails", "Windows", "Thumbnail and icon cache"))
                .unwrap()
                .0,
            "rule:thumbnails"
        );
        assert_eq!(
            key_of(&f("chromium", "Google Chrome", "Google Chrome cache"))
                .unwrap()
                .0,
            "chromium:Google Chrome"
        );
        assert_eq!(
            key_of(&f(
                "chromium-layout",
                "SecretProject",
                "SecretProject cache"
            )),
            None
        );
        assert_eq!(key_of(&f("leftover", "In AppData", "My Tax Files")), None);
        // A rule's basis changes when what it counts changes.
        assert_ne!(
            key_of(&f("user-temp", "", "")).unwrap().1,
            key_of(&f("windows-temp", "", "")).unwrap().1
        );

        // Drives: the letter and standard folders, never a folder's own name.
        let mut tree = DirNode {
            name: "/d".into(),
            ..Default::default()
        };
        let mut users = DirNode {
            name: "Users".into(),
            ..Default::default()
        };
        let mut me = DirNode {
            name: "me".into(),
            ..Default::default()
        };
        me.children.push(DirNode {
            name: "Downloads".into(),
            bytes: 300,
            ..Default::default()
        });
        me.children.push(DirNode {
            name: "Videos".into(),
            bytes: 900,
            unreadable: 1,
            ..Default::default()
        });
        users.children.push(me);
        tree.children.push(users);
        let dirs = KnownDirs {
            userprofile: Some(PathBuf::from("/d/Users/me")),
            downloads: Some(PathBuf::from("/d/Users/me/Downloads")),
            desktop: Some(PathBuf::from("/d/Users/me/Desktop")),
            documents: Some(PathBuf::from("/d/Users/me/Documents")),
            pictures: Some(PathBuf::from("/d/Users/me/Pictures")),
            videos: Some(PathBuf::from("/d/Users/me/Videos")),
            music: Some(PathBuf::from("/d/Users/me/Music")),
            ..Default::default()
        };
        let view = |letter: &str| DriveView {
            letter: letter.into(),
            root: Path::new("/d"),
            total: 1000,
            free: 400,
            tree: &tree,
            scanned: true,
        };
        let got = measured(None, &[view("D:")], &[0], &dirs, NOW);
        let keys: Vec<&str> = got.current.iter().map(|c| c.size.key.as_str()).collect();
        // Videos had an unreadable folder: a lower bound isn't kept, and it is reported as skipped.
        assert_eq!(keys, ["used:D:", "dir:downloads"]);
        assert_eq!(got.current[0].size.bytes, 600);
        assert_eq!(
            got.skipped,
            vec![Skipped {
                drive: 0,
                folders: vec!["Your Videos folder"],
                findings: 0
            }]
        );
        assert!(measured(None, &[view("mydisk")], &[0], &dirs, NOW)
            .current
            .is_empty());
    }

    #[test]
    fn measured_tracks_onedrive_redirected_personal_folders_and_ignores_unscanned_drives() {
        const MB: u64 = 1024 * 1024;
        let mut tree = DirNode {
            name: "/c".into(),
            ..Default::default()
        };
        let mut users = DirNode {
            name: "Users".into(),
            ..Default::default()
        };
        let mut alex = DirNode {
            name: "Alex".into(),
            ..Default::default()
        };
        let mut onedrive = DirNode {
            name: "OneDrive".into(),
            ..Default::default()
        };
        onedrive.children.push(DirNode {
            name: "Desktop".into(),
            bytes: 2 * MB,
            ..Default::default()
        });
        onedrive.children.push(DirNode {
            name: "Documents".into(),
            bytes: 5 * MB,
            ..Default::default()
        });
        onedrive.children.push(DirNode {
            name: "Pictures".into(),
            bytes: 8 * MB,
            ..Default::default()
        });
        alex.children.push(onedrive);
        // A stale empty local Documents folder under %USERPROFILE% must not be
        // chosen when KnownDirs points Documents at OneDrive.
        alex.children.push(DirNode {
            name: "Documents".into(),
            bytes: 1_500_000,
            ..Default::default()
        });
        users.children.push(alex);
        tree.children.push(users);

        let all_dirs = KnownDirs {
            userprofile: Some(PathBuf::from("/c/Users/Alex")),
            desktop: Some(PathBuf::from("/c/Users/Alex/OneDrive/Desktop")),
            documents: Some(PathBuf::from("/c/Users/Alex/OneDrive/Documents")),
            pictures: Some(PathBuf::from("/c/Users/Alex/OneDrive/Pictures")),
            // Redirected to an unscanned drive and a network share: must be ignored.
            videos: Some(PathBuf::from("/d/Media/Videos")),
            music: Some(PathBuf::from("//nas/share/Music")),
            ..Default::default()
        };
        let c_root = PathBuf::from("/c");
        let scoped = all_dirs.only_on(std::slice::from_ref(&c_root));
        let std_folders = standard_folders(&scoped);
        assert!(std_folders.iter().any(
            |(k, _, p)| *k == "documents" && p == Path::new("/c/Users/Alex/OneDrive/Documents")
        ));
        assert!(!std_folders
            .iter()
            .any(|(k, _, _)| *k == "videos" || *k == "music"));

        let view = DriveView {
            letter: "C:".into(),
            root: &c_root,
            total: 100 * MB,
            free: 40 * MB,
            tree: &tree,
            scanned: true,
        };
        let got = measured(None, &[view], &[0], &scoped, NOW);
        let by_key: Vec<(&str, u64)> = got
            .current
            .iter()
            .map(|c| (c.size.key.as_str(), c.size.bytes))
            .collect();
        assert_eq!(
            by_key,
            vec![
                ("used:C:", 60 * MB),
                ("dir:desktop", 2 * MB),
                ("dir:documents", 5 * MB),
                ("dir:pictures", 8 * MB),
            ]
        );
        // Folders moved out of the profile get a different basis, so a size
        // kept for the old %USERPROFILE%\Documents is never compared with them.
        let letter = b'C' as u64;
        assert!(got
            .current
            .iter()
            .filter(|c| c.size.key.starts_with("dir:"))
            .all(|c| c.size.basis == letter | MOVED_FOLDER));
        let mut local = scoped.clone();
        local.documents = Some(PathBuf::from("/c/Users/Alex/Documents"));
        let view = DriveView {
            letter: "C:".into(),
            root: &c_root,
            total: 100 * MB,
            free: 40 * MB,
            tree: &tree,
            scanned: true,
        };
        let got = measured(None, &[view], &[0], &local, NOW);
        let docs = got
            .current
            .iter()
            .find(|c| c.size.key == "dir:documents")
            .unwrap();
        assert_eq!((docs.size.bytes, docs.size.basis), (1_500_000, letter));
    }

    #[test]
    fn reports_skipped_standard_folders_and_catalog_findings_per_drive() {
        use crate::model::{Action, Confidence, Group, Scope};
        let make_finding = |rule: &'static str, path: &str, unreadable: u32| Finding {
            group: Group::CachesTemp,
            title: rule.into(),
            app: "Windows".into(),
            paths: vec![PathBuf::from(path)],
            bytes: 500,
            files: 2,
            newest: 0,
            confidence: Confidence::Verified,
            action: Action::DeleteNow,
            consequence: String::new(),
            evidence: vec![],
            personal: vec![],
            inside: vec![],
            preselect: true,
            rebuilt: true,
            rule: Some(rule),
            scope: Scope::default(),
            seen: vec![],
            measured_at: 0,
            unreadable,
            exclude: vec![],
            denied: vec![],
            left_by: None,
        };
        let mut tree_c = DirNode {
            name: "/c".into(),
            ..Default::default()
        };
        tree_c.children.push(DirNode {
            name: "Windows".into(),
            bytes: 2000,
            unreadable: 2,
            ..Default::default()
        });
        tree_c.children.push(DirNode {
            name: "ProgramData".into(),
            bytes: 1000,
            denied: true,
            ..Default::default()
        });
        tree_c.children.push(DirNode {
            name: "Program Files".into(),
            bytes: 1500,
            ..Default::default()
        });

        let dirs = KnownDirs {
            windir: Some(PathBuf::from("/c/Windows")),
            programdata: Some(PathBuf::from("/c/ProgramData")),
            program_files: Some(PathBuf::from("/c/Program Files")),
            ..Default::default()
        };
        let views = [DriveView {
            letter: "C:".into(),
            root: Path::new("/c"),
            total: 10_000,
            free: 4_000,
            tree: &tree_c,
            scanned: true,
        }];
        let findings = [
            make_finding("windows-temp", "/c/Windows/Temp", 1),
            make_finding("thumbnails", "/c/Users/me/Explorer", 0),
            // Non-catalog finding with unreadable > 0 is never tracked, so not counted as skipped.
            make_finding("leftover", "/c/Users/me/OldApp", 3),
        ];

        let got = measured(Some(&findings), &views, &[0], &dirs, NOW);
        let keys: Vec<&str> = got.current.iter().map(|c| c.size.key.as_str()).collect();
        assert_eq!(keys, ["rule:thumbnails", "used:C:", "dir:program-files"]);
        assert_eq!(
            got.skipped,
            vec![Skipped {
                drive: 0,
                folders: vec!["ProgramData", "Windows folder"],
                findings: 1,
            }]
        );
    }

    fn test_temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mopper-hist-worker-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn worker_save_then_forget_leaves_no_file() {
        let base = test_temp_dir("save-forget");
        let dir = base.join("Mopper");
        let repaints = Arc::new(AtomicUsize::new(0));
        let repaints_cb = Arc::clone(&repaints);
        let mut worker = HistoryWorker::new(Arc::new(move || {
            repaints_cb.fetch_add(1, Ordering::SeqCst);
        }));
        let mut h = History::new(NOW);
        h.record(NOW, utc_date, [size(NOW, "rule:thumbnails", 1024)]);
        worker.enqueue(HistoryJob::Save {
            op_gen: 1,
            dir: dir.clone(),
            history: h,
        });
        worker.enqueue(HistoryJob::Forget {
            op_gen: 2,
            dir: dir.clone(),
        });
        worker.flush();
        assert!(!dir.join(FILE).exists());
        assert!(!dir.exists());
        assert!(repaints.load(Ordering::SeqCst) >= 1);
        let mut saw_forget = false;
        while let Some(res) = worker.try_recv() {
            if let HistoryResult::Forgotten { op_gen: 2, result } = res {
                assert!(result.is_ok());
                saw_forget = true;
            }
        }
        assert!(saw_forget);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn worker_coalesces_consecutive_saves_under_backpressure() {
        let base = test_temp_dir("coalesce");
        let dir = base.join("Mopper");
        let mut worker = HistoryWorker::new(Arc::new(|| {}));
        worker.set_paused(true);
        for i in 1..=5u64 {
            let mut h = History::new(NOW);
            h.record(NOW, utc_date, [size(NOW, "rule:thumbnails", i * 1000)]);
            worker.enqueue(HistoryJob::Save {
                op_gen: i,
                dir: dir.clone(),
                history: h,
            });
        }
        worker.set_paused(false);
        worker.flush();
        assert_eq!(
            worker.save_count(),
            1,
            "5 queued saves should coalesce into 1 disk write"
        );
        match load(&dir) {
            Loaded::On(h) => {
                assert_eq!(h.sizes.len(), 1);
                assert_eq!(h.sizes[0].bytes, 5000);
            }
            other => panic!("expected Loaded::On, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn worker_drop_flushes_pending_save_cleanly() {
        let base = test_temp_dir("drop-flush");
        let dir = base.join("Mopper");
        {
            let mut worker = HistoryWorker::new(Arc::new(|| {}));
            worker.set_paused(true);
            let mut h = History::new(NOW);
            h.record(NOW, utc_date, [size(NOW, "rule:thumbnails", 42_000)]);
            worker.enqueue(HistoryJob::Save {
                op_gen: 1,
                dir: dir.clone(),
                history: h,
            });
            // Drop unpauses, drains the queued save, and joins before returning.
        }
        match load(&dir) {
            Loaded::On(h) => {
                assert_eq!(h.sizes.len(), 1);
                assert_eq!(h.sizes[0].bytes, 42_000);
            }
            other => panic!("expected Loaded::On after Drop flush, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn load_wraps_invalid_utf8_and_keeps_guards_without_technical_duplication() {
        let base = test_temp_dir("utf8-and-guards");
        let dir = base.join("Mopper");
        std::fs::create_dir_all(&dir).unwrap();

        // Invalid UTF-8 bytes: plain-English summary, raw FromUtf8Error only in technical.
        std::fs::write(dir.join(FILE), [0xFF, 0xFE, 0x00, 0x80]).unwrap();
        match load(&dir) {
            Loaded::Unreadable(why) => {
                let msg = why.message();
                assert!(
                    msg.contains("valid text") || msg.contains("damaged"),
                    "unexpected UTF-8 summary: {msg}"
                );
                assert!(
                    !msg.contains("invalid utf-8"),
                    "raw FromUtf8Error leaked into summary: {msg}"
                );
                let tech = why
                    .technical()
                    .expect("FromUtf8Error should be in technical");
                assert!(
                    tech.to_lowercase().contains("utf-8"),
                    "unexpected technical details: {tech}"
                );
            }
            other => panic!("expected Loaded::Unreadable for invalid UTF-8, got {other:?}"),
        }

        // Newer header guard: plain-English summary with no duplicate technical detail.
        std::fs::write(dir.join(FILE), "mopper-history 2\n").unwrap();
        match load(&dir) {
            Loaded::Unreadable(why) => {
                assert!(why.contains("newer Mopper"));
                assert_eq!(why.technical(), None);
            }
            other => panic!("expected Loaded::Unreadable for newer header, got {other:?}"),
        }

        // Oversized file guard: plain-English summary with no duplicate technical detail.
        std::fs::write(dir.join(FILE), vec![b'x'; (MAX_FILE + 1) as usize]).unwrap();
        match load(&dir) {
            Loaded::Unreadable(why) => {
                assert!(why.contains("bigger"));
                assert_eq!(why.technical(), None);
            }
            other => panic!("expected Loaded::Unreadable for oversized file, got {other:?}"),
        }

        // Symlink guard on load, save, and forget keeps plain-English explanation without technical.
        #[cfg(unix)]
        {
            let elsewhere = base.join("elsewhere");
            std::fs::create_dir_all(&elsewhere).unwrap();
            let linked = base.join("LinkedMopper");
            std::os::unix::fs::symlink(&elsewhere, &linked).unwrap();
            let h = History::new(NOW);

            match load(&linked) {
                Loaded::Unreadable(why) => {
                    assert!(why.contains("link"));
                    assert_eq!(why.technical(), None);
                }
                other => panic!("expected Loaded::Unreadable for linked dir, got {other:?}"),
            }
            let save_err = save(&linked, &h).unwrap_err();
            assert!(save_err.contains("link"));
            assert_eq!(save_err.technical(), None);
            let forget_err = forget(&linked).unwrap_err();
            assert!(forget_err.contains("link"));
            assert_eq!(forget_err.technical(), None);
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn io_permission_errors_classify_into_plain_english_with_technical_details() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let base = test_temp_dir("io-perms");
        let dir = base.join("Mopper");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(FILE);
        let h = History::new(NOW);
        save(&dir, &h).unwrap();

        // Unreadable history.txt -> plain-English access-refused message + raw OS error in technical.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        match load(&dir) {
            Loaded::Unreadable(why) => {
                let msg = why.message();
                assert!(msg.contains("refused access"), "unexpected message: {msg}");
                assert!(
                    !msg.contains("os error"),
                    "raw os error leaked into message: {msg}"
                );
                assert!(
                    why.technical().is_some(),
                    "raw IO error should be stored in technical"
                );
            }
            other => panic!("expected Loaded::Unreadable on chmod 000, got {other:?}"),
        }
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();

        // Read-only directory -> save and forget fail with raw OS error only in technical.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let save_err = save(&dir, &h).unwrap_err();
        assert!(
            save_err.message().contains("refused access"),
            "unexpected save error: {}",
            save_err.message()
        );
        assert!(!save_err.message().contains("os error"));
        assert!(save_err.technical().is_some());

        let forget_err = forget(&dir).unwrap_err();
        assert!(
            forget_err.message().contains("refused access"),
            "unexpected forget error: {}",
            forget_err.message()
        );
        assert!(!forget_err.message().contains("os error"));
        assert!(forget_err.technical().is_some());

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }
}
