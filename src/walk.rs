//! Fast parallel directory walker.
//!
//! On Windows it enumerates with `FindFirstFileExW` using the basic info level
//! and large fetch buffers, which skips 8.3 names and needs no per-file stat.
//! The size tree keeps only folders above a threshold, so memory stays flat
//! no matter how many files the drive holds.

use crate::model::DirNode;
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    /// Junction or symlink: not followed, so nothing is counted twice.
    pub is_link: bool,
    pub size: u64,
    pub mtime: u64,
    /// Creation time, Unix seconds (0 = unknown). Comes with the listing on
    /// Windows, so it costs no extra system call.
    pub ctime: u64,
    /// Cloud-only placeholder: listed with a size but not stored on this PC.
    pub cloud: bool,
}

#[derive(Default)]
pub struct Counters {
    pub files: AtomicU64,
    pub dirs: AtomicU64,
    pub bytes: AtomicU64,
    pub denied: AtomicU64,
    /// Bytes left out because the files are newer than `older_than`.
    pub too_new: AtomicU64,
}

pub struct Walker<'a> {
    pub cancel: &'a AtomicBool,
    pub counters: &'a Counters,
    /// Folders smaller than this are folded into their parent.
    pub keep_min: u64,
    /// Only files last changed before this Unix time are counted in `bytes`
    /// (0 = count everything). Used for "older than 7 days" temp rules.
    pub older_than: u64,
    /// Where to note folders Windows refused to list at all (access
    /// denied), for *Retry as administrator* (decision 20). Nothing in them
    /// was counted, so measuring them as administrator adds without
    /// counting anything twice. `None`: don't note them.
    pub denied: Option<&'a std::sync::Mutex<Vec<PathBuf>>>,
}

const BIG_FILES: usize = 5;

impl Walker<'_> {
    pub fn walk(&self, path: &Path, name: String) -> DirNode {
        let mut node = DirNode { name, ..Default::default() };
        if self.cancel.load(Relaxed) {
            return node;
        }
        let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
        let mut files = 0u64;
        let mut big: Vec<(String, u64)> = Vec::new();
        let mut seen = 0u64;
        let res = list_dir(path, &mut |e: Entry| {
            seen += 1;
            // Links are never followed, and a link to a file holds nothing
            // itself: neither is counted, and cleanup never touches either.
            if e.is_link {
                return;
            }
            if e.is_dir {
                subdirs.push((path.join(&e.name), e.name));
                return;
            }
            if !crate::rules::covers(&[], self.older_than, &e.name, e.mtime, e.ctime) {
                self.counters.too_new.fetch_add(e.size, Relaxed);
                return;
            }
            files += 1;
            node.newest = node.newest.max(e.mtime);
            if e.cloud {
                node.cloud_bytes += e.size;
                return;
            }
            node.bytes += e.size;
            node.other_bytes += e.size;
            if e.size >= self.keep_min {
                big.push((e.name, e.size));
            }
        });
        if let Err(e) = res {
            node.denied = true;
            node.unreadable = 1;
            self.counters.denied.fetch_add(1, Relaxed);
            if let (Some(d), true) = (self.denied, seen == 0 && e.kind() == std::io::ErrorKind::PermissionDenied) {
                d.lock().unwrap_or_else(|p| p.into_inner()).push(path.to_path_buf());
            }
        }
        node.files = files;
        self.counters.files.fetch_add(files, Relaxed);
        self.counters.dirs.fetch_add(1, Relaxed);
        self.counters.bytes.fetch_add(node.bytes, Relaxed);
        big.sort_unstable_by_key(|a| std::cmp::Reverse(a.1));
        big.truncate(BIG_FILES);
        node.big_files = big;

        let children: Vec<DirNode> = if subdirs.len() > 1 {
            subdirs.into_par_iter().map(|(p, n)| self.walk(&p, n)).collect()
        } else {
            subdirs.into_iter().map(|(p, n)| self.walk(&p, n)).collect()
        };
        for c in children {
            node.bytes += c.bytes;
            node.files += c.files;
            node.cloud_bytes += c.cloud_bytes;
            node.newest = node.newest.max(c.newest);
            // Kept even when the child is folded away, so totals can say "at least".
            node.unreadable += c.unreadable;
            if c.bytes >= self.keep_min {
                node.children.push(c);
            } else {
                node.other_bytes += c.bytes;
            }
        }
        node.children.sort_unstable_by_key(|a| std::cmp::Reverse(a.bytes));
        node
    }
}

/// Unix seconds from a Windows FILETIME (100 ns ticks since 1601).
#[allow(dead_code)]
pub fn filetime_to_unix(ft: u64) -> u64 {
    (ft / 10_000_000).saturating_sub(11_644_473_600)
}

/// Every folder listed, in test builds only, so tests can show which
/// folders a scan stage read (e.g. nothing on a drive before consent).
#[cfg(test)]
pub(crate) static LISTED: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn trace(path: &Path) {
    LISTED.lock().unwrap().push(path.to_path_buf());
}

#[cfg(not(test))]
#[inline(always)]
fn trace(_: &Path) {}

#[cfg(windows)]
pub fn list_dir(path: &Path, f: &mut dyn FnMut(Entry)) -> std::io::Result<()> {
    crate::pace::obey();
    trace(path);
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::*;

    let s = path.as_os_str();
    let mut wide: Vec<u16> = Vec::with_capacity(s.len() + 8);
    let raw: Vec<u16> = s.encode_wide().collect();
    // Long-path prefix so deep folders (node_modules…) are not skipped.
    let has_prefix = raw.starts_with(&[b'\\' as u16, b'\\' as u16]);
    if !has_prefix {
        wide.extend("\\\\?\\".encode_utf16());
    }
    wide.extend_from_slice(&raw);
    if wide.last() != Some(&(b'\\' as u16)) {
        wide.push(b'\\' as u16);
    }
    wide.push(b'*' as u16);
    wide.push(0);

    unsafe {
        let mut data: WIN32_FIND_DATAW = std::mem::zeroed();
        let h = FindFirstFileExW(
            wide.as_ptr(),
            FindExInfoBasic,
            &mut data as *mut _ as *mut _,
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        );
        if h == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::from_raw_os_error(GetLastError() as i32));
        }
        loop {
            let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(260);
            let name16 = &data.cFileName[..len];
            let dot = name16 == [b'.' as u16] || name16 == [b'.' as u16, b'.' as u16];
            if !dot {
                let attr = data.dwFileAttributes;
                let is_dir = attr & FILE_ATTRIBUTE_DIRECTORY != 0;
                let reparse = attr & FILE_ATTRIBUTE_REPARSE_POINT != 0;
                // Name-surrogate tags are junctions/symlinks; cloud tags are not.
                let is_link = reparse && (data.dwReserved0 & 0x2000_0000) != 0;
                let cloud = attr
                    & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
                        | FILE_ATTRIBUTE_RECALL_ON_OPEN
                        | FILE_ATTRIBUTE_OFFLINE)
                    != 0;
                let ft = ((data.ftLastWriteTime.dwHighDateTime as u64) << 32)
                    | data.ftLastWriteTime.dwLowDateTime as u64;
                let ct = ((data.ftCreationTime.dwHighDateTime as u64) << 32)
                    | data.ftCreationTime.dwLowDateTime as u64;
                f(Entry {
                    name: String::from_utf16_lossy(name16),
                    is_dir,
                    is_link,
                    size: ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64,
                    mtime: filetime_to_unix(ft),
                    ctime: filetime_to_unix(ct),
                    cloud,
                });
            }
            if FindNextFileW(h, &mut data) == 0 {
                // Only ERROR_NO_MORE_FILES is a normal end. Anything else means
                // the listing stopped early, so the folder is only partly counted.
                let err = GetLastError();
                FindClose(h);
                if err == ERROR_NO_MORE_FILES {
                    return Ok(());
                }
                return Err(std::io::Error::from_raw_os_error(err as i32));
            }
        }
    }
}

#[cfg(not(windows))]
pub fn list_dir(path: &Path, f: &mut dyn FnMut(Entry)) -> std::io::Result<()> {
    crate::pace::obey();
    trace(path);
    for e in std::fs::read_dir(path)? {
        let Ok(e) = e else { continue };
        let Ok(ft) = e.file_type() else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        let secs = |t: std::io::Result<std::time::SystemTime>| {
            t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
        };
        let (size, mtime, ctime) = if ft.is_file() {
            match e.metadata() {
                Ok(m) => (m.len(), secs(m.modified()), secs(m.created())),
                Err(_) => (0, 0, 0),
            }
        } else {
            (0, 0, 0)
        };
        f(Entry {
            name,
            is_dir: ft.is_dir(),
            is_link: ft.is_symlink(),
            size,
            mtime,
            ctime,
            cloud: false,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn walks_and_folds_small_folders() {
        let dir = std::env::temp_dir().join(format!("mopper-walk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("big/inner")).unwrap();
        fs::create_dir_all(dir.join("small")).unwrap();
        fs::write(dir.join("big/inner/a.bin"), vec![0u8; 200_000]).unwrap();
        fs::write(dir.join("big/b.bin"), vec![0u8; 50_000]).unwrap();
        fs::write(dir.join("small/c.txt"), b"hi").unwrap();
        fs::write(dir.join("root.txt"), b"hello").unwrap();

        let cancel = AtomicBool::new(false);
        let counters = Counters::default();
        let w = Walker { cancel: &cancel, counters: &counters, keep_min: 1000, older_than: 0, denied: None };
        let n = w.walk(&dir, "root".into());
        assert_eq!(n.bytes, 250_007);
        assert_eq!(n.files, 4);
        assert_eq!(n.children.len(), 1, "small folder folded away");
        assert_eq!(n.children[0].name, "big");
        assert_eq!(n.other_bytes, 7);
        assert_eq!(n.children[0].child("inner").unwrap().big_files[0].1, 200_000);
        assert_eq!(counters.files.load(Relaxed), 4);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// "Old" means last changed and created before the limit. A file
    /// unpacked today with an old change time (as archives keep them) is new.
    #[test]
    fn counts_only_old_files_when_asked() {
        let dir = std::env::temp_dir().join(format!("mopper-age-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let ten_days_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 86_400);
        fs::write(dir.join("new.tmp"), vec![0u8; 300]).unwrap();
        // Changed ten days ago, created now: what unpacking an archive does.
        fs::write(dir.join("unpacked.tmp"), vec![0u8; 50]).unwrap();
        fs::File::options().write(true).open(dir.join("unpacked.tmp")).unwrap().set_modified(ten_days_ago).unwrap();
        // Changed and created ten days ago. Only Windows lets a program set
        // a creation time; elsewhere this is one more unpacked file.
        fs::write(dir.join("old.tmp"), vec![0u8; 700]).unwrap();
        let old = fs::File::options().write(true).open(dir.join("old.tmp")).unwrap();
        let times = fs::FileTimes::new().set_modified(ten_days_ago);
        #[cfg(windows)]
        let times = std::os::windows::fs::FileTimesExt::set_created(times, ten_days_ago);
        old.set_times(times).unwrap();
        drop(old);
        let birth_known = fs::metadata(dir.join("unpacked.tmp")).and_then(|m| m.created()).is_ok();

        let cancel = AtomicBool::new(false);
        let counters = Counters::default();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let w = Walker { cancel: &cancel, counters: &counters, keep_min: 0, older_than: now - 7 * 86_400, denied: None };
        let n = w.walk(&dir, "t".into());
        eprintln!("AGE: creation times known here: {birth_known}; counted {} B in {} file(s); left out as too new {} B", n.bytes, n.files, counters.too_new.load(Relaxed));
        let expected = match (cfg!(windows), birth_known) {
            (true, _) => ((700, 1), 350),
            (false, true) => ((0, 0), 1050),
            (false, false) => ((750, 2), 300),
        };
        assert_eq!(((n.bytes, n.files), counters.too_new.load(Relaxed)), expected);
        fs::remove_dir_all(&dir).unwrap();
    }
}
