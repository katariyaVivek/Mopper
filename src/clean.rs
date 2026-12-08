//! The only code in Mopper that deletes anything (decision 24).
//!
//! Build 2 cleans exactly one kind of finding: a catalog rule whose `cleanup`
//! switch is on (today only Explorer's thumbnail and icon cache). At the
//! moment of cleaning it checks again everything the scan relied on:
//!
//! - the finding comes from that rule and says "delete now";
//! - each folder is still one the rule points to on this PC, and it and every
//!   folder above it is a real folder, not a link to somewhere else;
//! - on Windows the folder is then held open so that, until cleaning ends,
//!   nobody can move, delete or replace it or (on NTFS) a folder above it,
//!   and Windows is asked where the open folder really is: if that isn't the
//!   expected path, nothing is deleted;
//! - only files *directly* in that folder that `rules::covers` accepts, that
//!   the scan measured, and that are no bigger now than when measured are
//!   touched. So Mopper never deletes more than the button showed. Files
//!   that appeared or grew since are left and reported; subfolders, links
//!   and every other file are left alone;
//! - a file Windows won't delete is skipped and reported, never retried or
//!   forced, and Mopper never changes its permissions or attributes.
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
    /// Windows refused access: still open in a way Windows reports as
    /// "access denied", protected by permissions, or already being deleted.
    /// Mopper can't tell these apart. Left in place.
    pub denied: Vec<(String, u64)>,
    /// Appeared or grew after the scan, so not part of what was confirmed.
    pub changed: Vec<(String, u64)>,
    /// Anything else that went wrong, as full sentences.
    pub problems: Vec<String>,
    pub free_before: Option<u64>,
    pub free_after: Option<u64>,
}

impl Receipt {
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
    FolderChanged(PathBuf),
}

impl Refused {
    pub fn text(&self) -> String {
        match self {
            Refused::NotCleanable => "This build can't clean this item, so nothing was deleted.".into(),
            Refused::FolderChanged(p) => format!(
                "{} is no longer the folder Mopper scanned (it moved, or it or a folder above it is now a link). Nothing was deleted. Scan again.",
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

#[cfg(test)]
thread_local! {
    /// Tests only: stop (panic) right after this many deletions.
    static FAIL_AFTER: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Clean one finding, pushing each deleted file to `done` the moment it is
/// gone, so a caller can still report it if cleaning stops partway.
pub fn clean_logged(f: &Finding, dirs: &KnownDirs, drive_root: &Path, done: &Mutex<Vec<(String, u64)>>) -> Result<Receipt, Refused> {
    let rule = f.rule.and_then(rules::by_id).filter(|r| r.cleanup);
    let Some(rule) = rule else { return Err(Refused::NotCleanable) };
    if f.action != Action::DeleteNow || f.scope.only_files != rule.only_files || f.scope.min_age_days != rule.min_age_days {
        return Err(Refused::NotCleanable);
    }
    // Every folder must still be one the rule points to; it and every folder
    // above it must be real folders; and it is held open until we're done.
    let allowed: Vec<String> = rule.patterns.iter().flat_map(|p| rules::expand(p, dirs)).map(|p| norm(&p)).collect();
    let mut pins = Vec::new();
    for p in &f.paths {
        if !allowed.contains(&norm(p)) || !real_chain(p) {
            return Err(Refused::FolderChanged(p.clone()));
        }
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
        for e in entries {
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
            let meta = match e.metadata() {
                Ok(m) => m,
                Err(err) => {
                    if rules::covers(f.scope.only_files, 0, &name, 0) {
                        r.problems.push(format!("{name} was left: Mopper couldn't read its details ({err})."));
                    }
                    continue;
                }
            };
            if !meta.file_type().is_file() || is_reparse(&meta) {
                continue;
            }
            let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            if !rules::covers(f.scope.only_files, cutoff, &name, mtime) {
                continue;
            }
            // Only what the scan measured, at no more than its measured size.
            match f.seen.iter().find(|s| s.0 == name) {
                Some(s) if meta.len() <= s.1 => {}
                _ => {
                    r.changed.push((name, meta.len()));
                    continue;
                }
            }
            match fs::remove_file(e.path()) {
                Ok(()) => {
                    done.lock().unwrap_or_else(|p| p.into_inner()).push((name.clone(), meta.len()));
                    r.deleted_files += 1;
                    r.deleted_bytes += meta.len();
                    r.deleted.push((name, meta.len()));
                    #[cfg(test)]
                    if FAIL_AFTER.with(|c| c.get()) == Some(r.deleted_files) {
                        panic!("test: cleaner stopped after {} deletion(s)", r.deleted_files);
                    }
                }
                Err(err) if in_use(&err) => r.in_use.push((name, meta.len())),
                Err(err) if denied(&err) => r.denied.push((name, meta.len())),
                Err(err) => r.problems.push(format!("{name} was left: {err}")),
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

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A folder in its own right, not a junction or symbolic link.
fn real_folder(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_dir() && !is_reparse(&m))
}

/// `p` is written with plain names only (no `.` or `..`), and every folder on
/// the way to it, from the drive down, is a real folder and not a link. This
/// includes %LOCALAPPDATA% itself: if it is redirected, Mopper refuses.
fn real_chain(p: &Path) -> bool {
    let mut cur = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => cur.push(c.as_os_str()),
            Component::Normal(n) => {
                cur.push(n);
                if !real_folder(&cur) {
                    return false;
                }
            }
            Component::CurDir | Component::ParentDir => return false,
        }
    }
    true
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

#[cfg(not(windows))]
fn pin(dir: &Path) -> Option<()> {
    real_folder(dir).then_some(())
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
/// (on toolchains that don't delete them), files already being deleted and
/// some files another program still has mapped; Mopper can't tell which.
fn denied(e: &std::io::Error) -> bool {
    (cfg!(windows) && e.raw_os_error() == Some(5)) || e.kind() == std::io::ErrorKind::PermissionDenied
}

#[cfg(test)]
mod tests {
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
    fn scanned(paths: Vec<PathBuf>) -> Finding {
        let mut f = finding(paths, "thumbnails");
        scan(&mut f);
        f
    }

    fn setup(tag: &str) -> (PathBuf, KnownDirs, PathBuf) {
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

    // ---- Regression tests from the 2026-12 oversight hearing (Q10-Q12) ----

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
            eprintln!("NORM {}: {:?}", p.display(), r.as_ref().map(|r| r.deleted_files));
            assert!(matches!(r, Err(Refused::FolderChanged(_))), "{}", p.display());
            assert!(ex.join("thumbcache_32.db").exists());
        }
        let mut trailing = ex.clone().into_os_string();
        trailing.push(std::path::MAIN_SEPARATOR_STR);
        let r = clean(&scanned(vec![PathBuf::from(&trailing)]), &dirs, &base);
        eprintln!("NORM trailing separator: {:?}", r.as_ref().map(|r| r.deleted_files));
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
            let m = fs::symlink_metadata(from).unwrap();
            eprintln!("JUNCTION {} -> {} (reparse point: {})", from.display(), to.display(), is_reparse(&m));
        }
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
        eprintln!("REDIRECT {tag}: link at {} -> {:?}; target thumbcache survived: {survived}; keep.txt survived: {}", from.display(), r.as_ref().map(|r| (r.deleted_files, r.deleted_bytes)), moved_ex.join("keep.txt").exists());
        unlink(&from);
        assert!(matches!(r, Err(Refused::FolderChanged(_))), "{tag}: not refused");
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

    #[cfg(windows)]
    #[test]
    fn a_read_only_file_is_deleted_or_reported_never_lost() {
        let (base, dirs, ex) = setup("readonly");
        let p = ex.join("thumbcache_32.db");
        fs::write(&p, vec![0u8; 100]).unwrap();
        let mut perm = fs::metadata(&p).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&p, perm).unwrap();
        let r = clean(&scanned(vec![ex.clone()]), &dirs, &base).unwrap();
        eprintln!("READ-ONLY: deleted {}, in use {:?}, problems {:?}, still there: {}", r.deleted_files, r.in_use, r.problems, p.exists());
        if p.exists() {
            assert_eq!(r.deleted_files, 0);
            assert!(r.in_use.is_empty(), "a read-only file is not 'in use'");
            assert_eq!(r.denied.len() + r.problems.len(), 1, "reported");
            let mut perm = fs::metadata(&p).unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            fs::set_permissions(&p, perm).unwrap();
        } else {
            assert_eq!(r.deleted_files, 1);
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
        eprintln!("ACL DENIED: deleted {}, in use {:?}, problems {:?}, still there: {}", r.deleted_files, r.in_use, r.problems, p.exists());
        icacls(&[ex.as_os_str(), "/remove:d".as_ref(), "*S-1-1-0".as_ref()]);
        icacls(&[p.as_os_str(), "/remove:d".as_ref(), "*S-1-1-0".as_ref()]);
        assert!(p.exists());
        assert!(r.in_use.is_empty(), "access denied was reported as 'in use': {:?}", r.in_use);
        assert_eq!(r.denied.len(), 1, "reported as refused by Windows");
        fs::remove_dir_all(&base).unwrap();
    }

    /// Fault injection: the cleaner stops (panics) after its first deletion.
    /// What it deleted before stopping is still known, and matches the disk.
    #[test]
    fn an_interrupted_clean_still_reports_what_it_deleted() {
        let (base, dirs, ex) = setup("stop");
        for n in ["thumbcache_16.db", "thumbcache_32.db", "thumbcache_48.db"] {
            fs::write(ex.join(n), vec![0u8; 100]).unwrap();
        }
        let f = scanned(vec![ex.clone()]);
        let done = std::sync::Arc::new(Mutex::new(Vec::new()));
        let (d, b) = (done.clone(), base.clone());
        let joined = std::thread::spawn(move || {
            FAIL_AFTER.with(|c| c.set(Some(1)));
            clean_logged(&f, &dirs, &b, &d)
        })
        .join();
        let done = done.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let mut left: Vec<String> = fs::read_dir(&ex).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        eprintln!("INTERRUPTED: cleaner thread ended in a panic: {}; logged as deleted: {done:?}; still on disk: {left:?}", joined.is_err());
        assert!(joined.is_err());
        assert_eq!(done.len(), 1);
        assert!(!ex.join(&done[0].0).exists(), "the logged file is really gone");
        assert_eq!(left.len(), 2);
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
        assert!(matches!(clean(&f, &dirs, &base), Err(Refused::FolderChanged(_))));
        assert!(real.join("thumbcache_32.db").exists());
        fs::remove_dir_all(&base).unwrap();
    }
}
