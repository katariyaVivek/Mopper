//! The only code in Mopper that deletes anything (decision 24).
//!
//! Build 2 cleans exactly one kind of finding: a catalog rule whose `cleanup`
//! switch is on (today only Explorer's thumbnail and icon cache). At the
//! moment of cleaning it checks again everything the scan relied on:
//!
//! 1. the finding comes from that rule and says "delete now";
//! 2. each folder is still one the rule points to on this PC, and it and every
//!    folder above it, from the drive down, is a real folder, not a link to
//!    somewhere else;
//! 3. on Windows the folder is then held open so that, until cleaning ends,
//!    nobody can move, delete or replace it or (on NTFS) a folder above it,
//!    and Windows is asked where the open folder really is: if that isn't the
//!    expected path, nothing is deleted;
//! 4. only files *directly* in that folder that `rules::covers` accepts and
//!    whose names the scan measured are considered. Subfolders, links and
//!    every other file are left alone;
//! 5. on Windows each such file is opened (without following links, and
//!    without letting anyone else write to, rename or delete it while it is
//!    open), checked through that handle — a plain file, only one name, still
//!    in that folder, no bigger than measured — and deleted through the same
//!    handle. So the file that was checked is the file that is deleted, at the
//!    size that was checked, and Mopper never deletes more than the button
//!    showed. A file that is new or bigger is left and reported;
//! 6. a file Windows won't delete (in use, permissions, read-only) is skipped
//!    and reported, never retried or forced, and Mopper never changes its
//!    permissions or attributes.
//!
//! What this does *not* bind: which version of a file it is. If Explorer
//! rewrote a cache file after the scan without it growing, the new version is
//! deleted; it is the same cache file, by name, in the same folder.
//!
//! Deleted files are gone for good; they do not go to the Recycle Bin
//! (decision 10). The receipt reports what actually happened, next to what
//! the scan measured. Each deletion is also logged as it happens, so if
//! cleaning stops partway the window can still say what was deleted.

use crate::model::{Action, Finding};
use crate::platform::{self, norm, KnownDirs};
use crate::rules;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Debug, Default)]
pub struct Receipt {
    /// What the scan measured before cleaning.
    pub measured: u64,
    pub deleted_files: u64,
    pub deleted_bytes: u64,
    /// Every file deleted, with its size.
    pub deleted: Vec<(String, u64)>,
    /// Open in another program (sharing or lock violation). Left in place.
    pub in_use: Vec<(String, u64)>,
    /// Windows refused access: read-only, protected by permissions, already
    /// being deleted, or still open in a way Windows reports as "access
    /// denied". Mopper can't tell these apart. Left in place.
    pub denied: Vec<(String, u64)>,
    /// New or bigger than when measured, or no longer a plain file, so not
    /// part of what was confirmed. Left in place.
    pub changed: Vec<(String, u64)>,
    /// Anything else that went wrong, as full sentences.
    pub problems: Vec<String>,
    pub free_before: Option<u64>,
    pub free_after: Option<u64>,
    /// The cleaner stopped partway: only `deleted` (what it logged before
    /// stopping) is known; nothing else is.
    pub stopped: bool,
}

impl Receipt {
    /// What is known about a finding when the cleaner stopped partway: the
    /// files it logged as deleted, and nothing more.
    pub fn stopped_partway(measured: u64, done: Vec<(String, u64)>) -> Receipt {
        Receipt {
            measured,
            deleted_files: done.len() as u64,
            deleted_bytes: done.iter().map(|d| d.1).sum(),
            deleted: done,
            problems: vec![
                "Cleaning stopped partway. Above is what Mopper logged as deleted before it stopped; it can't tell what happened after that. Scan again to see what's left.".into(),
            ],
            stopped: true,
            ..Default::default()
        }
    }

    pub fn in_use_bytes(&self) -> u64 {
        self.in_use.iter().map(|x| x.1).sum()
    }
    /// Files left for any reason (in use, refused, new or grown).
    pub fn left(&self) -> (usize, u64) {
        let all = self.in_use.iter().chain(&self.denied).chain(&self.changed);
        all.fold((0, 0), |(n, b), x| (n + 1, b + x.1))
    }
    /// Change in the drive's free space, if both readings worked. Other
    /// programs writing at the same time make this differ from `deleted_bytes`.
    pub fn free_gained(&self) -> Option<i64> {
        Some(self.free_after? as i64 - self.free_before? as i64)
    }
}

/// Why cleaning did not start. Nothing was deleted.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    NotCleanable,
    /// Missing, not a folder this rule covers, or changed while being checked.
    FolderChanged(PathBuf),
    /// The folder, or one above it, is a junction or symbolic link.
    Linked(PathBuf),
}

impl Refused {
    pub fn text(&self) -> String {
        match self {
            Refused::NotCleanable => "This build can't clean this item, so nothing was deleted.".into(),
            Refused::FolderChanged(p) => format!(
                "{} is no longer the folder Mopper scanned (it is missing, moved, or changed while Mopper was checking it). Nothing was deleted. Scan again.",
                p.display()
            ),
            Refused::Linked(p) => format!(
                "{} is reached through a link (a junction or symbolic link), so Mopper won't delete anything there: it can't be sure where those files really are. Nothing was deleted. This can be a deliberate setup, such as AppData moved to another drive.",
                p.display()
            ),
        }
    }
}

/// Clean one finding. `drive_root` is only used to read free space.
#[cfg(test)]
pub fn clean(f: &Finding, dirs: &KnownDirs, drive_root: &Path) -> Result<Receipt, Refused> {
    clean_logged(f, dirs, drive_root, &Mutex::new(Vec::new()))
}

/// Tests only: a callback run at named moments during cleaning.
#[cfg(test)]
type Hook = Box<dyn FnMut(&str, &Path, &str)>;

/// Tests only: stop (panic) right after this many deletions in this folder.
/// Shared by all threads, so a test can stop the window's own cleaner
/// thread; keyed by folder, so tests running at the same time don't meet.
#[cfg(test)]
pub(crate) static FAIL_AFTER: Mutex<Vec<(PathBuf, u64)>> = Mutex::new(Vec::new());

#[cfg(test)]
fn fail_after(dir: &Path) -> Option<u64> {
    FAIL_AFTER.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|(d, _)| d == dir).map(|x| x.1)
}

#[cfg(test)]
thread_local! {
    /// Tests only: the folder listing fails at this entry (0 = the first).
    static FAIL_LISTING_AT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    /// Tests only: reading this file's details fails.
    static FAIL_DETAILS_OF: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// Tests only: called at "before pin" (folder, ""), "listed" and "opened"
    /// (folder, file name), so a test can change things at that moment.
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

/// Clean one finding, pushing each deleted file to `done` the moment it is
/// gone, so a caller can still report it if cleaning stops partway.
pub fn clean_logged(f: &Finding, dirs: &KnownDirs, drive_root: &Path, done: &Mutex<Vec<(String, u64)>>) -> Result<Receipt, Refused> {
    // (1) The rule, and the finding as that rule measured it.
    let rule = f.rule.and_then(rules::by_id).filter(|r| r.cleanup);
    let Some(rule) = rule else { return Err(Refused::NotCleanable) };
    if f.action != Action::DeleteNow || f.scope.only_files != rule.only_files || f.scope.min_age_days != rule.min_age_days {
        return Err(Refused::NotCleanable);
    }
    // (2) Every folder must still be one the rule points to, reached without
    // links; (3) then it is held open until we're done.
    let allowed: Vec<String> = rule.patterns.iter().flat_map(|p| rules::expand(p, dirs)).map(|p| norm(&p)).collect();
    let mut pins = Vec::new();
    for p in &f.paths {
        if !allowed.contains(&norm(p)) {
            return Err(Refused::FolderChanged(p.clone()));
        }
        chain(p)?;
        hook("before pin", p, "");
        match pin(p) {
            Some(h) => pins.push(h),
            None => return Err(Refused::FolderChanged(p.clone())),
        }
    }

    let mut r = Receipt { measured: f.bytes, free_before: platform::free_space(drive_root), ..Default::default() };
    let cutoff = if f.scope.min_age_days == 0 {
        0
    } else {
        now_unix().saturating_sub(f.scope.min_age_days as u64 * 86_400)
    };
    for dir in &f.paths {
        let entries = match fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) => {
                r.problems.push(format!("Couldn't open {}: {e}", dir.display()));
                continue;
            }
        };
        for (_i, e) in entries.enumerate() {
            #[cfg(test)]
            let e = if FAIL_LISTING_AT.with(|c| c.get()) == Some(_i) { Err(std::io::Error::other("test: listing failed")) } else { e };
            let e = match e {
                Ok(e) => e,
                Err(err) => {
                    // The listing stopped early: say so rather than imply
                    // every matching file was seen.
                    r.problems.push(format!("Windows stopped listing {} partway ({err}), so some files weren't checked.", dir.display()));
                    break;
                }
            };
            let name = e.file_name().to_string_lossy().into_owned();
            // Not followed: a link reports itself, never its target.
            let meta = e.metadata();
            #[cfg(test)]
            let meta = if FAIL_DETAILS_OF.with(|c| c.borrow().as_deref() == Some(name.as_str())) { Err(std::io::Error::other("test: details unreadable")) } else { meta };
            let meta = match meta {
                Ok(m) => m,
                Err(err) => {
                    if rules::covers(f.scope.only_files, 0, &name, 0) {
                        r.problems.push(format!("{name} was left: Mopper couldn't read its details ({err})."));
                    }
                    continue;
                }
            };
            // (4) Plain files the rule covers, by name, that the scan measured.
            if !meta.file_type().is_file() || is_reparse(&meta) {
                continue;
            }
            let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            if !rules::covers(f.scope.only_files, cutoff, &name, mtime) {
                continue;
            }
            let max = match f.seen.iter().find(|s| s.0 == name) {
                Some(s) if meta.len() <= s.1 => s.1,
                _ => {
                    r.changed.push((name, meta.len()));
                    continue;
                }
            };
            hook("listed", dir, &name);
            // (5) Checked and deleted through one handle.
            match remove_checked(dir, &name, max, cutoff) {
                Removal::Deleted(n) => {
                    done.lock().unwrap_or_else(|p| p.into_inner()).push((name.clone(), n));
                    r.deleted_files += 1;
                    r.deleted_bytes += n;
                    r.deleted.push((name, n));
                    #[cfg(test)]
                    if fail_after(dir) == Some(r.deleted_files) {
                        panic!("test: cleaner stopped after {} deletion(s)", r.deleted_files);
                    }
                }
                Removal::Changed(n) => r.changed.push((name, n)),
                Removal::Linked => {
                    r.problems.push(format!("{name} was left: it also has another name elsewhere on the drive (a hard link), so deleting it here wouldn't free space."))
                }
                // (6) Never retried or forced.
                Removal::Failed(err) if in_use(&err) => r.in_use.push((name, meta.len())),
                Removal::Failed(err) if denied(&err) => r.denied.push((name, meta.len())),
                Removal::Failed(err) => r.problems.push(format!("{name} was left: {err}")),
            }
        }
    }
    drop(pins);
    for v in [&mut r.in_use, &mut r.denied, &mut r.changed] {
        v.sort_by(|a, b| b.1.cmp(&a.1));
    }
    r.free_after = platform::free_space(drive_root);
    Ok(r)
}

/// What happened to one file.
#[derive(Debug)]
enum Removal {
    /// Deleted; its size, read through the handle that deleted it.
    Deleted(u64),
    /// No longer a plain file, bigger than measured, or too new. Left.
    Changed(u64),
    /// It has more than one name (hard links). Left.
    Linked,
    /// Windows refused. Left.
    Failed(std::io::Error),
}

/// Opens `dir\name` without following links and without letting anyone else
/// write to, rename or delete it while it is open; checks through that handle
/// that it is a plain file with one name, directly in `dir`, no bigger than
/// `max` and old enough for `cutoff`; then deletes it through the same handle.
/// The file checked is the file deleted, at the size checked.
#[cfg(windows)]
fn remove_checked(dir: &Path, name: &str, max: u64, cutoff: u64) -> Removal {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO,
        FILE_DISPOSITION_INFO_EX, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FileDispositionInfo,
        FileDispositionInfoEx, SYNCHRONIZE,
    };
    let path = dir.join(name);
    let file = match fs::OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) => return Removal::Failed(e),
    };
    let h = file.as_raw_handle();
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(h as _, &mut info) } == 0 {
        return Removal::Failed(std::io::Error::last_os_error());
    }
    let size = ((info.nFileSizeHigh as u64) << 32) | info.nFileSizeLow as u64;
    let ticks = ((info.ftLastWriteTime.dwHighDateTime as u64) << 32) | info.ftLastWriteTime.dwLowDateTime as u64;
    let mtime = (ticks / 10_000_000).saturating_sub(11_644_473_600);
    if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0 || size > max || !rules::covers(&[], cutoff, name, mtime) {
        return Removal::Changed(size);
    }
    if info.nNumberOfLinks > 1 {
        return Removal::Linked;
    }
    match final_path(h) {
        Some(real) if norm(&real) == norm(&long_path(dir).join(name)) => {}
        _ => return Removal::Failed(std::io::Error::other("it moved while Mopper was checking it")),
    }
    hook("opened", dir, name);
    // POSIX-style delete: the name goes as soon as this handle closes. Not
    // forced: a read-only file is refused (access denied) and left.
    let ex = FILE_DISPOSITION_INFO_EX { Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS };
    let ok = unsafe { SetFileInformationByHandle(h as _, FileDispositionInfoEx, &ex as *const _ as *const _, std::mem::size_of_val(&ex) as u32) };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        // File systems or Windows versions without it (invalid function, not
        // supported, invalid parameter): the classic call, on the same handle.
        if !matches!(err.raw_os_error(), Some(1 | 50 | 87)) {
            return Removal::Failed(err);
        }
        let old = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        if unsafe { SetFileInformationByHandle(h as _, FileDispositionInfo, &old as *const _ as *const _, std::mem::size_of_val(&old) as u32) } == 0 {
            return Removal::Failed(std::io::Error::last_os_error());
        }
    }
    drop(file);
    Removal::Deleted(size)
}

/// Development fallback (Linux): the same checks, but by path, so it does not
/// close the gap between checking and deleting. Mopper only cleans on Windows.
#[cfg(not(windows))]
fn remove_checked(dir: &Path, name: &str, max: u64, cutoff: u64) -> Removal {
    use std::os::unix::fs::MetadataExt;
    let path = dir.join(name);
    let m = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) => return Removal::Failed(e),
    };
    if !m.file_type().is_file() || m.len() > max || !rules::covers(&[], cutoff, name, m.mtime().max(0) as u64) {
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

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A folder in its own right, not a junction or symbolic link.
#[cfg(not(windows))]
fn real_folder(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_dir() && !is_reparse(&m))
}

/// `p` is written with plain names only (no `.` or `..`), and every folder on
/// the way to it, from the drive down, is a real folder and not a link. This
/// includes %LOCALAPPDATA% itself: if it is redirected, Mopper refuses.
fn chain(p: &Path) -> Result<(), Refused> {
    let mut cur = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => cur.push(c.as_os_str()),
            Component::Normal(n) => {
                cur.push(n);
                match fs::symlink_metadata(&cur) {
                    Ok(m) if is_reparse(&m) => return Err(Refused::Linked(p.to_path_buf())),
                    Ok(m) if m.file_type().is_dir() => {}
                    _ => return Err(Refused::FolderChanged(p.to_path_buf())),
                }
            }
            Component::CurDir | Component::ParentDir => return Err(Refused::FolderChanged(p.to_path_buf())),
        }
    }
    Ok(())
}

/// Opens the folder without following links and without letting anyone
/// delete or rename it while the handle is open, then asks Windows where the
/// open folder really is. `None` if it isn't exactly `dir`.
#[cfg(windows)]
fn pin(dir: &Path) -> Option<fs::File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    const FILE_LIST_DIRECTORY: u32 = 0x1;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_WRITE: u32 = 0x2;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let h = fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)
        .ok()?;
    let m = h.metadata().ok()?;
    if !m.is_dir() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return None;
    }
    let real = final_path(h.as_raw_handle())?;
    (norm(&real) == norm(&long_path(dir))).then_some(h)
}

/// Development fallback (Linux): the folder resolves to itself, with no link
/// anywhere on the way. Nothing is held open.
#[cfg(not(windows))]
fn pin(dir: &Path) -> Option<()> {
    let real = fs::canonicalize(dir).ok()?;
    (real_folder(dir) && norm(&real) == norm(dir)).then_some(())
}

/// Where an open handle really is, every junction and link resolved.
#[cfg(windows)]
fn final_path(h: std::os::windows::io::RawHandle) -> Option<PathBuf> {
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut buf = vec![0u16; 1024];
    // FILE_NAME_NORMALIZED | VOLUME_NAME_DOS = 0.
    let n = unsafe { GetFinalPathNameByHandleW(h as _, buf.as_mut_ptr(), buf.len() as u32, 0) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    let s = String::from_utf16_lossy(&buf[..n]);
    let s = match s.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => s.strip_prefix(r"\\?\").unwrap_or(&s).to_string(),
    };
    Some(PathBuf::from(s))
}

/// `p` with any 8.3 short names (e.g. RUNNER~1) written out in full.
#[cfg(windows)]
fn long_path(p: &Path) -> PathBuf {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
    let w: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetLongPathNameW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return p.to_path_buf();
    }
    PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]))
}

#[cfg(windows)]
fn is_reparse(m: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    m.file_type().is_symlink() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse(m: &fs::Metadata) -> bool {
    m.file_type().is_symlink()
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
    (cfg!(windows) && e.raw_os_error() == Some(5)) || e.kind() == std::io::ErrorKind::PermissionDenied
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::{Confidence, Group, Scope};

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
            action: Action::DeleteNow,
            consequence: String::new(),
            evidence: vec![],
            personal: vec![],
            inside: vec![],
            preselect: true,
            rebuilt: true,
            rule: Some(r.id),
            scope: Scope { min_age_days: r.min_age_days, only_files: r.only_files },
            seen: vec![],
        }
    }

    /// The scan's own measurement of the finding's folders, as the button
    /// would show it.
    fn scan(f: &mut Finding) {
        let s = crate::scanner::size_files(&f.paths, f.scope);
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
        let dirs = KnownDirs { local_appdata: Some(local), ..Default::default() };
        (base, dirs, explorer)
    }

    #[test]
    fn deletes_only_the_cache_databases() {
        let (base, dirs, ex) = setup("only");
        for (n, len) in [("thumbcache_32.db", 300), ("thumbcache_idx.db", 20), ("iconcache_16.db", 50)] {
            fs::write(ex.join(n), vec![0u8; len]).unwrap();
        }
        // Neighbours that must survive.
        let keep = ["thumbcache_32.db.bak", "notes.db", "ExplorerStartupLog.etl", "iconcache.txt"];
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
        assert_eq!((r.deleted_files, r.deleted_bytes), (3, 370));
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        for n in keep {
            assert!(ex.join(n).exists(), "{n} must survive");
        }
        assert!(ex.join("thumbcache_dir.db").join("inner.db").exists());
        assert_eq!(fs::read(&outside).unwrap(), b"mine");
        #[cfg(unix)]
        assert!(fs::symlink_metadata(ex.join("thumbcache_link.db")).is_ok(), "links are left alone");
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn refuses_other_rules_and_other_folders() {
        let (base, dirs, ex) = setup("refuse");
        fs::write(ex.join("thumbcache_32.db"), b"x").unwrap();
        // A rule without the cleanup switch.
        let f = finding(vec![ex.clone()], "user-temp");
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
        assert!(matches!(clean(&f, &dirs, &base), Err(Refused::FolderChanged(_))));
        assert!(other.join("thumbcache_32.db").exists());
        assert!(ex.join("thumbcache_32.db").exists(), "nothing deleted on refusal");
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
        s.replace(&twice, "%TEMP%").replace(&once, "%TEMP%").replace(&t, "%TEMP%")
    }

    /// Test output quotes paths raw, through `{:?}` and through nested
    /// `{:?}`; none of them may name the temporary folder itself.
    #[test]
    fn test_output_names_no_temp_folder() {
        let p = std::env::temp_dir().join("mopper-x").join("y");
        let nested = format!("{:?}", vec![format!("Phase({:?})", format!("Scanning {}", p.display()))]);
        let s = rel_text(&format!("{} {:?} {nested}", p.display(), p));
        let t = std::env::temp_dir().display().to_string();
        let t = t.trim_end_matches(['\\', '/']);
        eprintln!("SCRUB: {s}");
        assert!(!s.contains(t) && !s.contains(&t.replace('\\', "\\\\")), "{s}");
        assert_eq!(s.matches("%TEMP%").count(), 3, "{s}");
    }

    fn outcome(r: &Result<Receipt, Refused>) -> String {
        match r {
            Ok(r) => format!("deleted {} file(s), {} B", r.deleted_files, r.deleted_bytes),
            Err(Refused::NotCleanable) => "refused: NotCleanable".into(),
            Err(Refused::FolderChanged(_)) => "refused: FolderChanged".into(),
            Err(Refused::Linked(_)) => "refused: Linked".into(),
        }
    }

    pub(crate) fn listing(dir: &Path) -> Vec<(String, u64)> {
        let mut v: Vec<(String, u64)> = fs::read_dir(dir).unwrap().flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e.metadata().map_or(0, |m| m.len()))).collect();
        v.sort();
        v
    }

    /// Cleaning `dir` panics right after `n` deletions, on any thread.
    pub(crate) fn stop_after(dir: &Path, n: u64) {
        FAIL_AFTER.lock().unwrap_or_else(|p| p.into_inner()).push((dir.to_path_buf(), n));
    }

    pub(crate) fn dont_stop(dir: &Path) {
        FAIL_AFTER.lock().unwrap_or_else(|p| p.into_inner()).retain(|(d, _)| d != dir);
    }

    fn set_hook(f: impl FnMut(&str, &Path, &str) + 'static) {
        HOOK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
    }

    fn clear_faults() {
        HOOK.with(|h| *h.borrow_mut() = None);
        FAIL_LISTING_AT.with(|c| c.set(None));
        FAIL_DETAILS_OF.with(|c| *c.borrow_mut() = None);
    }

    #[test]
    fn leaves_files_that_arrived_after_the_scan() {
        let (base, dirs, ex) = setup("late");
        fs::write(ex.join("thumbcache_32.db"), vec![0u8; 300]).unwrap();
        let f = scanned(vec![ex.clone()]);
        fs::write(ex.join("thumbcache_2560.db"), vec![0u8; 5000]).unwrap();
        let r = clean(&f, &dirs, &base).unwrap();
        eprintln!("LATE FILE: shown {} B; deleted {} files, {} B; late file still there: {}; reported as new or grown: {:?}", f.bytes, r.deleted_files, r.deleted_bytes, ex.join("thumbcache_2560.db").exists(), r.changed);
        assert!(r.deleted_bytes <= f.bytes, "deleted {} B but the button showed {} B", r.deleted_bytes, f.bytes);
        assert!(ex.join("thumbcache_2560.db").exists(), "a file that arrived after the scan was deleted");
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
        eprintln!("GROWN FILE: shown {} B; deleted {} files, {} B; grown file still there: {}; reported as new or grown: {:?}", f.bytes, r.deleted_files, r.deleted_bytes, ex.join("thumbcache_32.db").exists(), r.changed);
        assert!(r.deleted_bytes <= f.bytes, "deleted {} B but the button showed {} B", r.deleted_bytes, f.bytes);
        assert!(!ex.join("thumbcache_idx.db").exists(), "the unchanged file is deleted");
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn refuses_paths_with_dot_components_and_accepts_a_trailing_separator() {
        let (base, dirs, ex) = setup("norm");
        let local = base.join("Local");
        let dotdot = local.join("Microsoft").join("Windows").join("..").join("Windows").join("Explorer");
        let dot = local.join("Microsoft").join(".").join("Windows").join("Explorer");
        for p in [dotdot, dot] {
            fs::write(ex.join("thumbcache_32.db"), b"x").unwrap();
            let r = clean(&finding(vec![p.clone()], "thumbnails"), &dirs, &base);
            eprintln!("NORM {}: {}", rel(&p), outcome(&r));
            assert!(matches!(r, Err(Refused::FolderChanged(_))), "{}", p.display());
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
            let out = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(from).arg(to).output().unwrap();
            assert!(out.status.success(), "mklink /J: {}", String::from_utf8_lossy(&out.stderr));
        }
        let m = fs::symlink_metadata(from).unwrap();
        eprintln!("JUNCTION {} -> {} (reparse point: {})", rel(from), rel(to), is_reparse(&m));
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
        assert!(matches!(r, Err(Refused::Linked(_))), "{tag}: not refused as a link");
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
        let target = moved.join("Windows").join("Explorer").join("thumbcache_32.db");
        eprintln!("SWAP BEFORE PIN: {}; file behind the link survived: {}", outcome(&r), target.exists());
        unlink(&ms);
        assert!(matches!(r, Err(Refused::FolderChanged(_))));
        assert!(target.exists());
        fs::remove_dir_all(&base).unwrap();
    }

    /// The file is changed after it was listed and before it is opened for
    /// deletion. Mopper checks it again through the handle it deletes with.
    fn swap_after_listing(tag: &str, swap: impl Fn(&Path, &Path) -> String + 'static) -> (Result<Receipt, Refused>, PathBuf, PathBuf, PathBuf) {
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
        eprintln!("SWAP BIGGER: deleted {} B; changed {:?}; on disk {:?}", r.deleted_bytes, r.changed, listing(&ex));
        assert_eq!(r.deleted_files, 0);
        assert_eq!(r.changed, vec![("thumbcache_32.db".to_string(), 900)]);
        assert_eq!(fs::metadata(ex.join("thumbcache_32.db")).unwrap().len(), 900);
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
        eprintln!("SWAP HARD LINK: deleted {} B; problems {:?}; precious.db intact: {}; link still there: {}", r.deleted_bytes, r.problems, fs::read(&outside).unwrap() == vec![7u8; 100], ex.join("thumbcache_32.db").exists());
        assert_eq!(r.deleted_files, 0);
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
        eprintln!("SWAP SYMLINK: deleted {} B; changed {:?}; precious.db intact: {}; link still there: {link}", r.deleted_bytes, r.changed, fs::read(&outside).unwrap() == vec![7u8; 100]);
        assert_eq!(r.deleted_files, 0);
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
        eprintln!("SWAP SAME SIZE: deleted {} file(s), {} B (button showed 300 B); on disk {:?}; precious.db intact: {}", r.deleted_files, r.deleted_bytes, listing(&ex), fs::read(&outside).unwrap() == vec![7u8; 100]);
        assert_eq!((r.deleted_files, r.deleted_bytes), (1, 300));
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
        eprintln!("HELD FOR DELETION: deleted {} file(s), {} B (button showed {} B); on disk afterwards {:?}", r.deleted_files, r.deleted_bytes, f.bytes, listing(&ex));
        assert_eq!((r.deleted_files, r.deleted_bytes), (1, 300));
        assert!(listing(&ex).is_empty());
        assert!(tries.borrow().iter().all(|l| !l.contains("Ok(())")), "something changed the file while it was held");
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
        let held = fs::OpenOptions::new().read(true).share_mode(0x1 | 0x2).open(&p).unwrap();
        let r = clean(&scanned(vec![ex.clone()]), &dirs, &base).unwrap();
        eprintln!("SHARING VIOLATION: deleted {}, in use {:?}, problems {:?}, still there: {}", r.deleted_files, r.in_use, r.problems, p.exists());
        drop(held);
        assert!(p.exists());
        assert_eq!(r.in_use.len(), 1);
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
        let after = fs::metadata(&p).map(|m| format!("{:#x}", m.file_attributes())).unwrap_or_else(|e| format!("gone ({e})"));
        eprintln!("READ-ONLY: attributes before {before:#x} (0x1 = read-only); Mopper deleted {}, denied {:?}, in use {:?}, problems {:?}; still there: {}; attributes after {after}", r.deleted_files, r.denied, r.in_use, r.problems, p.exists());
        let other = base.join("std-readonly.db");
        fs::write(&other, b"x").unwrap();
        fs::set_permissions(&other, perm).unwrap();
        let other_before = fs::metadata(&other).unwrap().file_attributes();
        let std_result = fs::remove_file(&other);
        eprintln!("READ-ONLY: for comparison, std::fs::remove_file on a read-only file (attributes {other_before:#x}) -> {std_result:?}; still there: {}", other.exists());
        assert!(p.exists(), "a read-only file was deleted");
        assert_eq!(before & 0x1, 0x1);
        assert_eq!(r.deleted_files, 0);
        assert!(r.in_use.is_empty(), "a read-only file is not 'in use'");
        assert_eq!(r.denied.len(), 1, "reported as refused by Windows");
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
            let out = std::process::Command::new("icacls").args(args).output().unwrap();
            assert!(out.status.success(), "icacls {:?}: {}", args, String::from_utf8_lossy(&out.stdout));
        };
        icacls(&[p.as_os_str(), "/deny".as_ref(), "*S-1-1-0:(DE)".as_ref()]);
        icacls(&[ex.as_os_str(), "/deny".as_ref(), "*S-1-1-0:(DC)".as_ref()]);
        let r = clean(&scanned(vec![ex.clone()]), &dirs, &base).unwrap();
        eprintln!("ACL DENIED: deleted {}, in use {:?}, denied {:?}, problems {:?}, still there: {}", r.deleted_files, r.in_use, r.denied, r.problems, p.exists());
        icacls(&[ex.as_os_str(), "/remove:d".as_ref(), "*S-1-1-0".as_ref()]);
        icacls(&[p.as_os_str(), "/remove:d".as_ref(), "*S-1-1-0".as_ref()]);
        assert!(p.exists());
        assert!(r.in_use.is_empty(), "access denied was reported as 'in use': {:?}", r.in_use);
        assert_eq!(r.denied.len(), 1, "reported as refused by Windows");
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
        eprintln!("LISTING FAILS AT ENTRY 2: before {before:?}; deleted {:?}; problems {:?}; after {after:?}", r.deleted, r.problems.iter().map(|p| rel_text(p)).collect::<Vec<_>>());
        assert_eq!(r.deleted_files, 1);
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
        eprintln!("DETAILS UNREADABLE: before {before:?}; deleted {:?}; problems {:?}; after {after:?}", r.deleted, r.problems);
        assert_eq!(r.deleted_files, 1);
        assert_eq!(r.problems, vec!["thumbcache_32.db was left: Mopper couldn't read its details (test: details unreadable).".to_string()]);
        assert_eq!(after, vec![("thumbcache_32.db".to_string(), 100)]);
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
        let done = std::sync::Arc::new(Mutex::new(Vec::new()));
        let (d, b) = (done.clone(), base.clone());
        stop_after(&ex, 1);
        let joined = std::thread::spawn(move || clean_logged(&f, &dirs, &b, &d)).join();
        dont_stop(&ex);
        let done = done.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let after = listing(&ex);
        let (head, line) = crate::app::dock_after_stop(&done);
        eprintln!("INTERRUPTED: build: {}; cleaner thread ended in a panic: {}; before {before:?}; logged as deleted: {done:?}; after {after:?}", if cfg!(debug_assertions) { "debug" } else { "release" }, joined.is_err());
        eprintln!("INTERRUPTED: dock shows \"{head}\" / \"{line}\"");
        assert!(joined.is_err());
        assert_eq!(done.len(), 1);
        assert!(!ex.join(&done[0].0).exists(), "the logged file is really gone");
        assert_eq!(after.len(), 2);
        assert_eq!(head, "Cleaning stopped partway");
        assert!(line.starts_with("Deleted before it stopped: 1 file (100 B)."), "{line}");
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
        assert!(through.is_none());
        assert!(direct.is_some());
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
}
