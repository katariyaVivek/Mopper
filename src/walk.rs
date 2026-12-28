//! Fast parallel directory walker.
//!
//! On Windows it enumerates with `FindFirstFileExW` using the basic info level
//! and large fetch buffers, which skips 8.3 names and needs no per-file stat.
//! The size tree keeps only folders above a threshold, so memory stays flat
//! no matter how many files the drive holds.

use crate::model::DirNode;
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

pub struct Entry<'a> {
    #[cfg(windows)]
    raw_name: &'a [u16],
    #[cfg(not(windows))]
    raw_name: &'a std::ffi::OsStr,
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

impl<'a> Entry<'a> {
    /// Returns the raw UTF-16 filename slice without decoding or allocating.
    #[cfg(windows)]
    pub fn raw_name_wide(&self) -> &'a [u16] {
        self.raw_name
    }

    /// Returns the raw filename `OsStr` without allocating.
    #[cfg(not(windows))]
    pub fn raw_name_os(&self) -> &'a std::ffi::OsStr {
        self.raw_name
    }

    /// Decodes the entry name to an owned `String` (lossy for invalid sequences).
    #[cfg(windows)]
    pub fn name_to_string(&self) -> String {
        String::from_utf16_lossy(self.raw_name)
    }

    /// Decodes the entry name to an owned `String` (lossy for invalid sequences).
    #[cfg(not(windows))]
    pub fn name_to_string(&self) -> String {
        self.raw_name.to_string_lossy().into_owned()
    }

    /// Passes the entry name as `&str` to `f` without allocating when possible
    /// (lossy for invalid sequences).
    #[cfg(windows)]
    pub fn with_name<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        // MAX_PATH is 260 UTF-16 code units; worst-case UTF-8 is 3 bytes/unit (780 bytes).
        let mut buf = [0u8; 780];
        let mut pos = 0;
        let mut fits = true;
        for r in char::decode_utf16(self.raw_name.iter().copied()) {
            let c = r.unwrap_or(char::REPLACEMENT_CHARACTER);
            let n = c.len_utf8();
            if pos + n > buf.len() {
                fits = false;
                break;
            }
            c.encode_utf8(&mut buf[pos..pos + n]);
            pos += n;
        }
        if fits {
            f(std::str::from_utf8(&buf[..pos]).unwrap())
        } else {
            let owned = String::from_utf16_lossy(self.raw_name);
            f(&owned)
        }
    }

    /// Passes the entry name as `&str` to `f` without allocating when possible
    /// (lossy for invalid sequences).
    #[cfg(not(windows))]
    pub fn with_name<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        match self.raw_name.to_str() {
            Some(s) => f(s),
            None => {
                let owned = self.raw_name.to_string_lossy();
                f(&owned)
            }
        }
    }

    /// Passes the entry's lowercased file extension (without leading dot) to
    /// `f`, or `None` if it has no extension (no dot, leading dot only, or
    /// trailing dot). Avoids decoding the full filename on Windows and avoids
    /// heap allocation for ASCII extensions up to `EXT_STACK_LEN` bytes.
    #[cfg(windows)]
    pub fn with_ext_lower<R>(&self, f: impl FnOnce(Option<&str>) -> R) -> R {
        with_ext_lower_utf16(self.raw_name, f)
    }

    /// Passes the entry's lowercased file extension (without leading dot) to
    /// `f`, or `None` if it has no extension (no dot, leading dot only, or
    /// trailing dot). Avoids heap allocation for ASCII extensions up to
    /// `EXT_STACK_LEN` bytes.
    #[cfg(not(windows))]
    pub fn with_ext_lower<R>(&self, f: impl FnOnce(Option<&str>) -> R) -> R {
        self.with_name(|name| with_ext_lower_str(name, f))
    }

    /// Joins this entry's raw name onto `dir`.
    #[cfg(windows)]
    pub fn join_to(&self, dir: &Path) -> PathBuf {
        use std::os::windows::ffi::OsStringExt;
        let mut buf = [0u8; 780];
        let mut pos = 0;
        for r in char::decode_utf16(self.raw_name.iter().copied()) {
            let Ok(c) = r else {
                return dir.join(std::ffi::OsString::from_wide(self.raw_name));
            };
            let n = c.len_utf8();
            if pos + n > buf.len() {
                return dir.join(std::ffi::OsString::from_wide(self.raw_name));
            }
            c.encode_utf8(&mut buf[pos..pos + n]);
            pos += n;
        }
        dir.join(std::str::from_utf8(&buf[..pos]).unwrap())
    }

    /// Joins this entry's raw name onto `dir`.
    #[cfg(not(windows))]
    pub fn join_to(&self, dir: &Path) -> PathBuf {
        dir.join(self.raw_name)
    }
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
    /// Maximum child depth retained as `DirNode`s (0 folds all children into
    /// `other_bytes`). Deeper folders are still walked for totals.
    pub max_depth: usize,
    /// Only files last changed before this Unix time are counted in `bytes`
    /// (0 = count everything). Used for "older than 7 days" temp rules.
    pub older_than: u64,
    /// Where to note folders Windows refused to list at all (access
    /// denied), for *Retry as administrator* (decision 20). Nothing in them
    /// was counted, so measuring them as administrator adds without
    /// counting anything twice. `None`: don't note them.
    pub denied: Option<&'a std::sync::Mutex<Vec<PathBuf>>>,
}

/// Bounded tracker for the largest direct files in a directory, kept sorted
/// descending by size. Allocates a `String` only when an entry enters the top
/// `limit`, so large flat directories stay O(`limit`) in heap memory.
pub struct TopFiles {
    limit: usize,
    items: Vec<(String, u64)>,
}

impl TopFiles {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            items: Vec::with_capacity(limit),
        }
    }

    /// Considers a directory entry, recording `(name, size)` if it is a
    /// regular local file (not a directory, link, or cloud placeholder) and
    /// ranks within the top `limit` largest files seen so far.
    pub fn consider(&mut self, e: &Entry<'_>) {
        if self.limit == 0 || e.is_dir || e.is_link || e.cloud {
            return;
        }
        self.push_if_top(e.size, || e.name_to_string());
    }

    /// Considers a directory entry, recording `(name, online_size)` if it is a
    /// cloud-only placeholder file (not a directory or link) and ranks within
    /// the top `limit` largest cloud-only files seen so far.
    pub fn consider_cloud(&mut self, e: &Entry<'_>) {
        if self.limit == 0 || e.is_dir || e.is_link || !e.cloud {
            return;
        }
        self.push_if_top(e.size, || e.name_to_string());
    }

    /// Records a pre-filtered file size if it enters the top `limit`, invoking
    /// `name` lazily only when the entry is accepted.
    #[inline]
    fn push_if_top(&mut self, size: u64, name: impl FnOnce() -> String) {
        if self.limit == 0 {
            return;
        }
        if self.items.len() == self.limit {
            if size <= self.items[self.limit - 1].1 {
                return;
            }
            self.items.pop();
        }
        let pos = self
            .items
            .iter()
            .position(|(_, s)| size > *s)
            .unwrap_or(self.items.len());
        self.items.insert(pos, (name(), size));
    }

    pub fn into_vec(self) -> Vec<(String, u64)> {
        self.items
    }
}

/// Bounded top direct local and cloud-only files captured in a single directory pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirectTopFiles {
    pub local: Vec<(String, u64)>,
    pub cloud: Vec<(String, u64)>,
}

impl Walker<'_> {
    pub fn walk(&self, path: &Path, name: String) -> DirNode {
        let empty = HashSet::new();
        self.walk_at(path, name, 0, None, None, &empty)
    }

    /// Walks `path` while skipping any directory whose normalized path
    /// ([`crate::platform::norm`]) appears in `skip`.
    pub fn walk_excluding(&self, path: &Path, name: String, skip: &HashSet<String>) -> DirNode {
        self.walk_at(path, name, 0, None, None, skip)
    }

    /// Walks `path` while capturing up to `limit` largest direct local files
    /// in the same depth-0 listing pass.
    #[cfg(test)]
    pub fn walk_with_top_files(
        &self,
        path: &Path,
        name: String,
        limit: usize,
    ) -> (DirNode, Vec<(String, u64)>) {
        let (node, top) = self.walk_with_top_direct_files(path, name, limit);
        (node, top.local)
    }

    /// Walks `path` while capturing up to `limit` largest direct local files
    /// and up to `limit` largest direct cloud-only placeholder files in the
    /// same depth-0 listing pass.
    pub fn walk_with_top_direct_files(
        &self,
        path: &Path,
        name: String,
        limit: usize,
    ) -> (DirNode, DirectTopFiles) {
        let mut top_local = TopFiles::new(limit);
        let mut top_cloud = TopFiles::new(limit);
        let empty = HashSet::new();
        let node = self.walk_at(
            path,
            name,
            0,
            Some(&mut top_local),
            Some(&mut top_cloud),
            &empty,
        );
        (
            node,
            DirectTopFiles {
                local: top_local.into_vec(),
                cloud: top_cloud.into_vec(),
            },
        )
    }

    fn walk_at(
        &self,
        path: &Path,
        name: String,
        depth: usize,
        mut top_files: Option<&mut TopFiles>,
        mut top_cloud_files: Option<&mut TopFiles>,
        skip: &HashSet<String>,
    ) -> DirNode {
        let mut node = DirNode {
            name,
            ..Default::default()
        };
        if self.cancel.load(Relaxed) {
            return node;
        }
        if !skip.is_empty() && skip.contains(&crate::platform::norm(path)) {
            return node;
        }
        let keep_child_names = depth < self.max_depth && self.keep_min < u64::MAX;
        let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
        let mut files = 0u64;
        let mut seen = 0u64;
        let mut too_new_bytes = 0u64;
        let res = list_dir(path, &mut |e| {
            seen += 1;
            // Links are never followed, and a link to a file holds nothing
            // itself: neither is counted, and cleanup never touches either.
            if e.is_link {
                return;
            }
            if e.is_dir {
                let child_path = e.join_to(path);
                if !skip.is_empty() && skip.contains(&crate::platform::norm(&child_path)) {
                    return;
                }
                let child_name = if keep_child_names {
                    e.name_to_string()
                } else {
                    String::new()
                };
                subdirs.push((child_path, child_name));
                return;
            }
            if !crate::rules::covers(&[], self.older_than, "", e.mtime, e.ctime) {
                too_new_bytes += e.size;
                return;
            }
            files += 1;
            node.newest = node.newest.max(e.mtime);
            if e.cloud {
                node.cloud_files += 1;
                node.cloud_bytes += e.size;
                if let Some(top_cloud) = top_cloud_files.as_deref_mut() {
                    top_cloud.push_if_top(e.size, || e.name_to_string());
                }
                return;
            }
            node.bytes += e.size;
            node.other_bytes += e.size;
            if let Some(top) = top_files.as_deref_mut() {
                top.push_if_top(e.size, || e.name_to_string());
            }
        });
        if let Err(e) = res {
            node.denied = true;
            node.unreadable = 1;
            self.counters.denied.fetch_add(1, Relaxed);
            if let (Some(d), true) = (
                self.denied,
                seen == 0 && e.kind() == std::io::ErrorKind::PermissionDenied,
            ) {
                d.lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(path.to_path_buf());
            }
        }
        node.files = files;
        self.counters.files.fetch_add(files, Relaxed);
        self.counters.dirs.fetch_add(1, Relaxed);
        self.counters.bytes.fetch_add(node.bytes, Relaxed);
        if too_new_bytes > 0 {
            self.counters.too_new.fetch_add(too_new_bytes, Relaxed);
        }

        let next_depth = depth.saturating_add(1);
        let children: Vec<DirNode> = if subdirs.len() > 1 {
            subdirs
                .into_par_iter()
                .map(|(p, n)| self.walk_at(&p, n, next_depth, None, None, skip))
                .collect()
        } else {
            subdirs
                .into_iter()
                .map(|(p, n)| self.walk_at(&p, n, next_depth, None, None, skip))
                .collect()
        };
        for c in children {
            rollup_child(&mut node, c, depth, self.max_depth, self.keep_min);
        }
        if node.children.len() > 1 {
            node.children
                .sort_unstable_by_key(|a| std::cmp::Reverse(a.bytes));
        }
        node
    }
}

/// Rolls a child `DirNode`'s totals (including `cloud_files` and `cloud_bytes`)
/// up into `parent`, folding small children into `other_bytes` while preserving
/// cloud-only totals and unreadable counts.
#[inline]
fn rollup_child(
    parent: &mut DirNode,
    child: DirNode,
    depth: usize,
    max_depth: usize,
    keep_min: u64,
) {
    parent.bytes += child.bytes;
    parent.files += child.files;
    parent.cloud_files += child.cloud_files;
    parent.cloud_bytes += child.cloud_bytes;
    parent.newest = parent.newest.max(child.newest);
    // Kept even when the child is folded away, so totals can say "at least".
    parent.unreadable += child.unreadable;
    let keep = depth < max_depth
        && child.bytes >= keep_min
        && (depth == 0 || child.bytes > 0 || child.unreadable > 0 || child.cloud_files > 0);
    if keep {
        parent.children.push(child);
    } else {
        parent.other_bytes += child.bytes;
    }
}

/// Unix seconds from a Windows FILETIME (100 ns ticks since 1601).
#[cfg(windows)]
pub fn filetime_to_unix(ft: u64) -> u64 {
    (ft / 10_000_000).saturating_sub(11_644_473_600)
}

/// Every folder listed, in test builds only, so tests can show which
/// folders a scan stage read (e.g. nothing on a drive before consent).
#[cfg(test)]
pub(crate) static LISTED: std::sync::Mutex<Vec<std::path::PathBuf>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn trace(path: &Path) {
    LISTED.lock().unwrap().push(path.to_path_buf());
}

#[cfg(not(test))]
#[inline(always)]
fn trace(_: &Path) {}

/// Writes a Windows `FindFirstFileExW` wildcard pattern (`\\?\<path>\*\0`)
/// into `buf`, reusing its capacity. Paths already starting with `\\`
/// (UNC `\\server\share` or `\\?\...`) are not given another prefix.
#[cfg(any(windows, test))]
fn write_windows_search_pattern(wide_units: impl Iterator<Item = u16>, buf: &mut Vec<u16>) {
    buf.clear();
    let mut it = wide_units;
    let first = it.next();
    let second = it.next();
    // Long-path prefix so deep folders (node_modules…) are not skipped.
    let has_prefix = first == Some(b'\\' as u16) && second == Some(b'\\' as u16);
    if !has_prefix {
        buf.extend_from_slice(&[b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16]);
    }
    if let Some(c) = first {
        buf.push(c);
    }
    if let Some(c) = second {
        buf.push(c);
    }
    buf.extend(it);
    if buf.last() != Some(&(b'\\' as u16)) {
        buf.push(b'\\' as u16);
    }
    buf.push(b'*' as u16);
    buf.push(0);
}

#[cfg(windows)]
thread_local! {
    static WIDE_PATTERN: std::cell::RefCell<Vec<u16>> = std::cell::RefCell::new(Vec::with_capacity(268));
}

#[cfg(windows)]
pub fn list_dir(path: &Path, f: &mut impl FnMut(Entry<'_>)) -> std::io::Result<()> {
    crate::pace::obey();
    trace(path);
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::*;

    unsafe {
        let mut data: WIN32_FIND_DATAW = std::mem::zeroed();
        let h = WIDE_PATTERN.with(|cell| {
            let mut wide = cell.borrow_mut();
            write_windows_search_pattern(path.as_os_str().encode_wide(), &mut wide);
            FindFirstFileExW(
                wide.as_ptr(),
                FindExInfoBasic,
                &mut data as *mut _ as *mut _,
                FindExSearchNameMatch,
                std::ptr::null(),
                FIND_FIRST_EX_LARGE_FETCH,
            )
        });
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
                    raw_name: name16,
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
pub fn list_dir(path: &Path, f: &mut impl FnMut(Entry<'_>)) -> std::io::Result<()> {
    crate::pace::obey();
    trace(path);
    for e in std::fs::read_dir(path)? {
        let Ok(e) = e else { continue };
        let Ok(ft) = e.file_type() else { continue };
        let raw_name = e.file_name();
        let (size, mtime, ctime) = if ft.is_file() {
            match e.metadata() {
                Ok(m) => (
                    m.len(),
                    crate::model::unix_secs(m.modified()),
                    crate::model::unix_secs(m.created()),
                ),
                Err(_) => (0, 0, 0),
            }
        } else {
            (0, 0, 0)
        };
        f(Entry {
            raw_name: raw_name.as_os_str(),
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

/// Minimum file size included in the on-demand largest-files list (50 MiB).
pub const LARGEST_FILES_MIN_BYTES: u64 = 50 * 1024 * 1024;
/// Maximum number of largest files retained by the bounded min-heap.
pub const LARGEST_FILES_LIMIT: usize = 50;
/// Maximum number of top file extensions returned in the type breakdown.
pub const TOP_EXTENSIONS_LIMIT: usize = 10;
/// Cap on distinct extension keys tracked in memory; overflow folds into `"other"`.
const MAX_TRACKED_EXTENSIONS: usize = 4096;
/// Stack buffer length for ASCII-lowercased extensions without heap allocation.
const EXT_STACK_LEN: usize = 32;

/// Coarse file-type bucket for the on-demand breakdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileCategory {
    Videos = 0,
    ArchivesAndImages = 1,
    Images = 2,
    Audio = 3,
    Documents = 4,
    AppsAndInstallers = 5,
    Other = 6,
}

impl FileCategory {
    pub const ALL: [FileCategory; 7] = [
        FileCategory::Videos,
        FileCategory::ArchivesAndImages,
        FileCategory::Images,
        FileCategory::Audio,
        FileCategory::Documents,
        FileCategory::AppsAndInstallers,
        FileCategory::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FileCategory::Videos => "Videos",
            FileCategory::ArchivesAndImages => "Archives & disk images",
            FileCategory::Images => "Images",
            FileCategory::Audio => "Audio",
            FileCategory::Documents => "Documents",
            FileCategory::AppsAndInstallers => "Apps & installers",
            FileCategory::Other => "Other files",
        }
    }

    pub fn from_ext_lower(ext: &str) -> Self {
        match ext {
            "mp4" | "mkv" | "mov" | "avi" | "wmv" | "webm" | "m4v" | "flv" | "ts" | "mts"
            | "m2ts" | "mpg" | "mpeg" | "3gp" => FileCategory::Videos,
            "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "cab" | "iso"
            | "img" | "vhd" | "vhdx" | "vmdk" | "vdi" | "qcow2" | "dmg" | "wim" | "esd" => {
                FileCategory::ArchivesAndImages
            }
            "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "heic" | "heif"
            | "avif" | "svg" | "ico" | "psd" | "raw" | "cr2" | "nef" | "arw" | "dng" => {
                FileCategory::Images
            }
            "mp3" | "flac" | "wav" | "aac" | "m4a" | "ogg" | "opus" | "wma" | "aiff" | "alac" => {
                FileCategory::Audio
            }
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "rtf"
            | "csv" | "odt" | "ods" | "odp" | "epub" => FileCategory::Documents,
            "exe" | "msi" | "msix" | "appx" | "dll" | "sys" | "pdb" | "apk" | "deb" | "rpm" => {
                FileCategory::AppsAndInstallers
            }
            _ => FileCategory::Other,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LargeFile {
    pub path: PathBuf,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CategoryTotal {
    pub category: FileCategory,
    pub bytes: u64,
    pub files: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionTotal {
    pub ext: String,
    pub bytes: u64,
    pub files: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LargestFilesScan {
    pub files: Vec<LargeFile>,
    pub categories: Vec<CategoryTotal>,
    pub extensions: Vec<ExtensionTotal>,
    pub total_bytes: u64,
    pub total_files: u64,
    pub unreadable_dirs: u64,
    pub cloud_files_skipped: u64,
    pub cancelled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HeapFile {
    size: u64,
    path: PathBuf,
}

impl Ord for HeapFile {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.size
            .cmp(&other.size)
            .then_with(|| other.path.cmp(&self.path))
    }
}

impl PartialOrd for HeapFile {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Scans a Windows UTF-16 filename backwards for the last `.` and passes the
/// lowercased extension slice (without leading dot) to `f`, or `None` when no
/// dot exists, the dot is at index 0, or the dot is last. Lowercases ASCII
/// extensions up to `EXT_STACK_LEN` code units on the stack with zero heap
/// allocations, falling back to decoding only the extension slice otherwise.
#[cfg(any(windows, test))]
fn with_ext_lower_utf16<R>(raw_name: &[u16], f: impl FnOnce(Option<&str>) -> R) -> R {
    let Some(dot) = raw_name.iter().rposition(|&c| c == b'.' as u16) else {
        return f(None);
    };
    if dot == 0 || dot + 1 >= raw_name.len() {
        return f(None);
    }
    let ext = &raw_name[dot + 1..];
    if ext.len() <= EXT_STACK_LEN {
        let mut buf = [0u8; EXT_STACK_LEN];
        let mut all_ascii = true;
        for (dst, &cu) in buf.iter_mut().zip(ext) {
            if cu <= 0x7F {
                *dst = (cu as u8).to_ascii_lowercase();
            } else {
                all_ascii = false;
                break;
            }
        }
        if all_ascii {
            return f(Some(std::str::from_utf8(&buf[..ext.len()]).unwrap()));
        }
    }
    let lower = String::from_utf16_lossy(ext).to_lowercase();
    f(Some(&lower))
}

/// Extracts the file extension slice (without leading dot) from a file name.
/// Dotfiles like `.gitignore` without another dot have no extension.
#[cfg(not(windows))]
fn extract_ext(name: &str) -> Option<&str> {
    let dot = name.rfind('.')?;
    if dot == 0 || dot + 1 >= name.len() {
        return None;
    }
    Some(&name[dot + 1..])
}

#[cfg(not(windows))]
fn with_ext_lower_str<R>(name: &str, f: impl FnOnce(Option<&str>) -> R) -> R {
    let Some(raw_ext) = extract_ext(name) else {
        return f(None);
    };
    if raw_ext.is_ascii() && raw_ext.len() <= EXT_STACK_LEN {
        let mut stack_buf = [0u8; EXT_STACK_LEN];
        for (dst, &src) in stack_buf.iter_mut().zip(raw_ext.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        let lower = std::str::from_utf8(&stack_buf[..raw_ext.len()]).unwrap();
        f(Some(lower))
    } else {
        let lower = raw_ext.to_lowercase();
        f(Some(&lower))
    }
}

/// Bounded collector for the on-demand largest-files and file-type scan.
/// Allocates a `PathBuf` only when a file beats the bounded min-heap threshold,
/// and allocates an extension `String` only on the first sighting of a distinct
/// lowercase extension.
pub struct LargestFilesCollector {
    min_file_bytes: u64,
    max_files: usize,
    heap: BinaryHeap<Reverse<HeapFile>>,
    cat_bytes: [u64; 7],
    cat_files: [u64; 7],
    ext_totals: HashMap<String, (u64, u64)>,
    overflow_ext_bytes: u64,
    overflow_ext_files: u64,
    total_bytes: u64,
    total_files: u64,
    unreadable_dirs: u64,
    cloud_files_skipped: u64,
}

impl LargestFilesCollector {
    pub fn new(min_file_bytes: u64, max_files: usize) -> Self {
        Self {
            min_file_bytes,
            max_files,
            heap: BinaryHeap::with_capacity(max_files.saturating_add(1)),
            cat_bytes: [0; 7],
            cat_files: [0; 7],
            ext_totals: HashMap::new(),
            overflow_ext_bytes: 0,
            overflow_ext_files: 0,
            total_bytes: 0,
            total_files: 0,
            unreadable_dirs: 0,
            cloud_files_skipped: 0,
        }
    }

    /// Considers a single directory entry from `list_dir`.
    /// Skips directories, symbolic links/junctions, and cloud-only placeholders.
    pub fn consider_entry(&mut self, dir: &Path, e: &Entry<'_>) {
        if e.is_dir || e.is_link {
            return;
        }
        if e.cloud {
            self.cloud_files_skipped += 1;
            return;
        }
        self.total_files += 1;
        self.total_bytes += e.size;

        e.with_ext_lower(|ext| self.record_ext_lower(ext, e.size));

        if self.max_files > 0 && e.size >= self.min_file_bytes {
            let may_qualify = self.heap.len() < self.max_files
                || self.heap.peek().is_some_and(|min| e.size >= min.0.size);
            if may_qualify {
                self.push_heap_file(HeapFile {
                    size: e.size,
                    path: e.join_to(dir),
                });
            }
        }
    }

    fn push_heap_file(&mut self, cand: HeapFile) {
        if self.max_files == 0 {
            return;
        }
        if self.heap.len() < self.max_files {
            self.heap.push(Reverse(cand));
        } else if self.heap.peek().is_some_and(|min| cand > min.0) {
            self.heap.pop();
            self.heap.push(Reverse(cand));
        }
    }

    fn record_ext_lower(&mut self, ext_lower: Option<&str>, size: u64) {
        let (cat, key) = match ext_lower {
            Some(ext) => (FileCategory::from_ext_lower(ext), ext),
            None => (FileCategory::Other, ""),
        };
        let idx = cat as usize;
        self.cat_bytes[idx] += size;
        self.cat_files[idx] += 1;
        self.add_ext_key(key, size);
    }

    fn add_ext_key(&mut self, key: &str, size: u64) {
        if let Some((b, c)) = self.ext_totals.get_mut(key) {
            *b += size;
            *c += 1;
        } else if self.ext_totals.len() < MAX_TRACKED_EXTENSIONS {
            self.ext_totals.insert(key.to_owned(), (size, 1));
        } else {
            self.overflow_ext_bytes += size;
            self.overflow_ext_files += 1;
        }
    }

    /// Combines another collector's totals, top-N heap, and extension map into
    /// `self` while enforcing `max_files` and `MAX_TRACKED_EXTENSIONS` without
    /// extra `String` allocations.
    pub fn merge(&mut self, other: Self) {
        self.total_bytes += other.total_bytes;
        self.total_files += other.total_files;
        self.unreadable_dirs += other.unreadable_dirs;
        self.cloud_files_skipped += other.cloud_files_skipped;
        for (dst, src) in self.cat_bytes.iter_mut().zip(other.cat_bytes) {
            *dst += src;
        }
        for (dst, src) in self.cat_files.iter_mut().zip(other.cat_files) {
            *dst += src;
        }
        if self.heap.is_empty() && self.max_files == other.max_files {
            self.heap = other.heap;
        } else {
            for Reverse(file) in other.heap {
                self.push_heap_file(file);
            }
        }
        self.overflow_ext_bytes += other.overflow_ext_bytes;
        self.overflow_ext_files += other.overflow_ext_files;
        if self.ext_totals.is_empty() {
            self.ext_totals = other.ext_totals;
        } else {
            for (ext, (bytes, files)) in other.ext_totals {
                if let Some((b, c)) = self.ext_totals.get_mut(&ext) {
                    *b += bytes;
                    *c += files;
                } else if self.ext_totals.len() < MAX_TRACKED_EXTENSIONS {
                    self.ext_totals.insert(ext, (bytes, files));
                } else {
                    self.overflow_ext_bytes += bytes;
                    self.overflow_ext_files += files;
                }
            }
        }
    }

    pub fn into_result(mut self, cancelled: bool) -> LargestFilesScan {
        let mut files: Vec<LargeFile> = self
            .heap
            .into_iter()
            .map(|Reverse(f)| LargeFile {
                path: f.path,
                size: f.size,
            })
            .collect();
        files.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));

        let mut categories: Vec<CategoryTotal> = FileCategory::ALL
            .iter()
            .copied()
            .filter_map(|cat| {
                let idx = cat as usize;
                let files = self.cat_files[idx];
                let bytes = self.cat_bytes[idx];
                (files > 0 || bytes > 0).then_some(CategoryTotal {
                    category: cat,
                    bytes,
                    files,
                })
            })
            .collect();
        categories.sort_by(|a, b| {
            b.bytes
                .cmp(&a.bytes)
                .then_with(|| (a.category as usize).cmp(&(b.category as usize)))
        });

        if self.overflow_ext_files > 0 {
            let entry = self.ext_totals.entry("other".to_owned()).or_insert((0, 0));
            entry.0 += self.overflow_ext_bytes;
            entry.1 += self.overflow_ext_files;
        }

        let mut extensions: Vec<ExtensionTotal> = self
            .ext_totals
            .into_iter()
            .filter(|(_, (bytes, files))| *bytes > 0 || *files > 0)
            .map(|(ext, (bytes, files))| ExtensionTotal { ext, bytes, files })
            .collect();
        extensions.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.ext.cmp(&b.ext)));
        extensions.truncate(TOP_EXTENSIONS_LIMIT);

        LargestFilesScan {
            files,
            categories,
            extensions,
            total_bytes: self.total_bytes,
            total_files: self.total_files,
            unreadable_dirs: self.unreadable_dirs,
            cloud_files_skipped: self.cloud_files_skipped,
            cancelled,
        }
    }
}

/// Per-worker `LargestFilesCollector` pool reused across a full
/// `walk_largest_dir` traversal so collector creation and merging scale with
/// Rayon worker threads rather than branching directories.
struct WorkerCollectors {
    min_file_bytes: u64,
    max_files: usize,
    slots: Vec<Mutex<Option<LargestFilesCollector>>>,
    fallback: Mutex<Option<LargestFilesCollector>>,
    #[cfg(test)]
    created: AtomicUsize,
}

impl WorkerCollectors {
    fn new(min_file_bytes: u64, max_files: usize) -> Self {
        let slots = (0..rayon::current_num_threads())
            .map(|_| Mutex::new(None))
            .collect();
        Self {
            min_file_bytes,
            max_files,
            slots,
            fallback: Mutex::new(None),
            #[cfg(test)]
            created: AtomicUsize::new(0),
        }
    }

    /// Runs `f` with the current Rayon worker's collector (lazily initialized),
    /// or `fallback` when called outside a Rayon worker thread.
    /// Callers must not recurse or schedule Rayon work inside `f`.
    fn with_local<R>(&self, f: impl FnOnce(&mut LargestFilesCollector) -> R) -> R {
        let slot = rayon::current_thread_index()
            .and_then(|idx| self.slots.get(idx))
            .unwrap_or(&self.fallback);
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        let collector = guard.get_or_insert_with(|| {
            #[cfg(test)]
            self.created.fetch_add(1, Relaxed);
            LargestFilesCollector::new(self.min_file_bytes, self.max_files)
        });
        f(collector)
    }

    fn into_merged(self) -> LargestFilesCollector {
        let mut iter = self
            .slots
            .into_iter()
            .chain(std::iter::once(self.fallback))
            .filter_map(|slot| slot.into_inner().unwrap_or_else(|e| e.into_inner()));
        let Some(mut acc) = iter.next() else {
            return LargestFilesCollector::new(self.min_file_bytes, self.max_files);
        };
        for collector in iter {
            acc.merge(collector);
        }
        acc
    }

    #[cfg(test)]
    fn created_count(&self) -> usize {
        self.created.load(Relaxed)
    }
}

fn walk_largest_dir(
    dir: &Path,
    collectors: &WorkerCollectors,
    cancel: &AtomicBool,
    counters: &Counters,
) {
    if cancel.load(Relaxed) {
        return;
    }
    let mut subdirs: Vec<PathBuf> = Vec::new();
    let mut dir_files = 0u64;
    let mut dir_bytes = 0u64;
    let unreadable = collectors.with_local(|collector| {
        let res = list_dir(dir, &mut |e| {
            if e.is_link {
                return;
            }
            if e.is_dir {
                subdirs.push(e.join_to(dir));
                return;
            }
            if !e.cloud {
                dir_files += 1;
                dir_bytes += e.size;
            }
            collector.consider_entry(dir, &e);
        });
        if res.is_err() {
            collector.unreadable_dirs += 1;
            true
        } else {
            false
        }
    });
    if unreadable {
        counters.denied.fetch_add(1, Relaxed);
    }
    counters.files.fetch_add(dir_files, Relaxed);
    counters.bytes.fetch_add(dir_bytes, Relaxed);
    counters.dirs.fetch_add(1, Relaxed);

    if cancel.load(Relaxed) || subdirs.is_empty() {
        return;
    }
    if subdirs.len() == 1 {
        let sub = subdirs.pop().unwrap();
        drop(subdirs);
        walk_largest_dir(&sub, collectors, cancel, counters);
        return;
    }

    subdirs
        .into_par_iter()
        .for_each(|sub| walk_largest_dir(&sub, collectors, cancel, counters));
}

/// Walks `root` on demand using `list_dir` (obeying `pace::obey()` and
/// cooperative `cancel`), collecting up to `max_files` largest local non-link
/// files (`>= min_file_bytes`) and file-type totals without touching
/// `Walker::walk_at`.
pub fn scan_largest_files_and_types(
    root: &Path,
    min_file_bytes: u64,
    max_files: usize,
    cancel: &AtomicBool,
    counters: &Counters,
) -> std::io::Result<LargestFilesScan> {
    let collectors = WorkerCollectors::new(min_file_bytes, max_files);
    if cancel.load(Relaxed) {
        return Ok(collectors.into_merged().into_result(true));
    }
    let mut subdirs: Vec<PathBuf> = Vec::new();
    let mut dir_files = 0u64;
    let mut dir_bytes = 0u64;
    let root_res = collectors.with_local(|collector| {
        list_dir(root, &mut |e| {
            if e.is_link {
                return;
            }
            if e.is_dir {
                subdirs.push(e.join_to(root));
                return;
            }
            if !e.cloud {
                dir_files += 1;
                dir_bytes += e.size;
            }
            collector.consider_entry(root, &e);
        })
    });
    if let Err(err) = root_res {
        if cancel.load(Relaxed) {
            return Ok(collectors.into_merged().into_result(true));
        }
        return Err(err);
    }
    counters.files.fetch_add(dir_files, Relaxed);
    counters.bytes.fetch_add(dir_bytes, Relaxed);
    counters.dirs.fetch_add(1, Relaxed);

    if !cancel.load(Relaxed) && !subdirs.is_empty() {
        if subdirs.len() == 1 {
            let sub = subdirs.pop().unwrap();
            drop(subdirs);
            walk_largest_dir(&sub, &collectors, cancel, counters);
        } else {
            subdirs
                .into_par_iter()
                .for_each(|sub| walk_largest_dir(&sub, &collectors, cancel, counters));
        }
    }
    Ok(collectors.into_merged().into_result(cancel.load(Relaxed)))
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
        let w = Walker {
            cancel: &cancel,
            counters: &counters,
            keep_min: 1000,
            max_depth: usize::MAX,
            older_than: 0,
            denied: None,
        };
        let n = w.walk(&dir, "root".into());
        assert_eq!(n.bytes, 250_007);
        assert_eq!(n.files, 4);
        assert_eq!(n.children.len(), 1, "small folder folded away");
        assert_eq!(n.children[0].name, "big");
        assert_eq!(n.other_bytes, 7);
        assert_eq!(n.children[0].child("inner").unwrap().bytes, 200_000);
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
        let ten_days_ago =
            std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 86_400);
        fs::write(dir.join("new.tmp"), vec![0u8; 300]).unwrap();
        // Changed ten days ago, created now: what unpacking an archive does.
        fs::write(dir.join("unpacked.tmp"), vec![0u8; 50]).unwrap();
        fs::File::options()
            .write(true)
            .open(dir.join("unpacked.tmp"))
            .unwrap()
            .set_modified(ten_days_ago)
            .unwrap();
        // Changed and created ten days ago. Only Windows lets a program set
        // a creation time; elsewhere this is one more unpacked file.
        fs::write(dir.join("old.tmp"), vec![0u8; 700]).unwrap();
        let old = fs::File::options()
            .write(true)
            .open(dir.join("old.tmp"))
            .unwrap();
        let times = fs::FileTimes::new().set_modified(ten_days_ago);
        #[cfg(windows)]
        let times = std::os::windows::fs::FileTimesExt::set_created(times, ten_days_ago);
        old.set_times(times).unwrap();
        drop(old);
        let birth_known = fs::metadata(dir.join("unpacked.tmp"))
            .and_then(|m| m.created())
            .is_ok();

        let cancel = AtomicBool::new(false);
        let counters = Counters::default();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let w = Walker {
            cancel: &cancel,
            counters: &counters,
            keep_min: 0,
            max_depth: usize::MAX,
            older_than: now - 7 * 86_400,
            denied: None,
        };
        let n = w.walk(&dir, "t".into());
        eprintln!("AGE: creation times known here: {birth_known}; counted {} B in {} file(s); left out as too new {} B", n.bytes, n.files, counters.too_new.load(Relaxed));
        let expected = match (cfg!(windows), birth_known) {
            (true, _) => ((700, 1), 350),
            (false, true) => ((0, 0), 1050),
            (false, false) => ((750, 2), 300),
        };
        assert_eq!(
            ((n.bytes, n.files), counters.too_new.load(Relaxed)),
            expected
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn entry_name_helpers_handle_ascii_unicode_and_malformed() {
        let base = Path::new("/tmp/mopper-base");

        #[cfg(not(windows))]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;

            let ascii = Entry {
                raw_name: OsStr::new("thumbcache_256.db"),
                is_dir: false,
                is_link: false,
                size: 0,
                mtime: 0,
                ctime: 0,
                cloud: false,
            };
            assert_eq!(ascii.name_to_string(), "thumbcache_256.db");
            assert_eq!(ascii.with_name(|s| s.to_owned()), "thumbcache_256.db");
            assert_eq!(ascii.join_to(base), base.join("thumbcache_256.db"));

            let unicode = Entry {
                raw_name: OsStr::new("résumé-日本語.txt"),
                ..ascii
            };
            assert_eq!(unicode.name_to_string(), "résumé-日本語.txt");
            assert_eq!(unicode.with_name(|s| s.to_owned()), "résumé-日本語.txt");
            assert_eq!(unicode.join_to(base), base.join("résumé-日本語.txt"));

            let bad_raw = OsStr::from_bytes(b"bad-\xff-name.tmp");
            let malformed = Entry {
                raw_name: bad_raw,
                ..ascii
            };
            assert_eq!(malformed.name_to_string(), "bad-\u{FFFD}-name.tmp");
            assert_eq!(
                malformed.with_name(|s| s.to_owned()),
                "bad-\u{FFFD}-name.tmp"
            );
            assert_eq!(malformed.join_to(base), base.join(bad_raw));
        }

        #[cfg(windows)]
        {
            let ascii_u16: Vec<u16> = "thumbcache_256.db".encode_utf16().collect();
            let ascii = Entry {
                raw_name: &ascii_u16,
                is_dir: false,
                is_link: false,
                size: 0,
                mtime: 0,
                ctime: 0,
                cloud: false,
            };
            assert_eq!(ascii.name_to_string(), "thumbcache_256.db");
            assert_eq!(ascii.with_name(|s| s.to_owned()), "thumbcache_256.db");
            assert_eq!(ascii.join_to(base), base.join("thumbcache_256.db"));

            let unicode_u16: Vec<u16> = "résumé-日本語.txt".encode_utf16().collect();
            let unicode = Entry {
                raw_name: &unicode_u16,
                ..ascii
            };
            assert_eq!(unicode.name_to_string(), "résumé-日本語.txt");
            assert_eq!(unicode.with_name(|s| s.to_owned()), "résumé-日本語.txt");
            assert_eq!(unicode.join_to(base), base.join("résumé-日本語.txt"));

            let bad_u16: Vec<u16> = vec![b'b' as u16, 0xD800, b'd' as u16];
            let malformed = Entry {
                raw_name: &bad_u16,
                ..ascii
            };
            assert_eq!(malformed.name_to_string(), "b\u{FFFD}d");
            assert_eq!(malformed.with_name(|s| s.to_owned()), "b\u{FFFD}d");
            use std::os::windows::ffi::OsStringExt;
            assert_eq!(
                malformed.join_to(base),
                base.join(std::ffi::OsString::from_wide(&bad_u16))
            );
        }
    }

    #[test]
    fn windows_search_pattern_handles_prefixes_and_reuses_buffer() {
        let mut buf = Vec::new();
        let decode = |b: &[u16]| {
            assert_eq!(b.last(), Some(&0), "pattern must be NUL-terminated");
            String::from_utf16(&b[..b.len() - 1]).unwrap()
        };

        write_windows_search_pattern(r"C:\Users\me".encode_utf16(), &mut buf);
        assert_eq!(decode(&buf), r"\\?\C:\Users\me\*");

        write_windows_search_pattern(r"C:\".encode_utf16(), &mut buf);
        assert_eq!(decode(&buf), r"\\?\C:\*");

        write_windows_search_pattern(r"\\?\C:\Users\me".encode_utf16(), &mut buf);
        assert_eq!(decode(&buf), r"\\?\C:\Users\me\*");

        write_windows_search_pattern(r"\\server\share".encode_utf16(), &mut buf);
        assert_eq!(decode(&buf), r"\\server\share\*");

        write_windows_search_pattern("".encode_utf16(), &mut buf);
        assert_eq!(decode(&buf), r"\\?\*");

        let long_path = format!(r"C:\{}", "a".repeat(300));
        write_windows_search_pattern(long_path.encode_utf16(), &mut buf);
        assert_eq!(decode(&buf), format!(r"\\?\{}\*", long_path));
        let cap_after_long = buf.capacity();

        // Subsequent shorter path reuses the same allocation.
        write_windows_search_pattern(r"D:\tmp".encode_utf16(), &mut buf);
        assert_eq!(decode(&buf), r"\\?\D:\tmp\*");
        assert_eq!(buf.capacity(), cap_after_long);
    }

    #[test]
    fn skips_small_files_and_supports_keep_min_max() {
        let dir = std::env::temp_dir().join(format!("mopper-small-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        for i in 0..20 {
            fs::write(dir.join(format!("small_{i}.txt")), vec![0u8; 10]).unwrap();
        }
        fs::write(dir.join("large.bin"), vec![0u8; 5_000]).unwrap();
        fs::write(dir.join("sub/tiny.txt"), vec![0u8; 25]).unwrap();

        let cancel = AtomicBool::new(false);
        let counters = Counters::default();
        let w = Walker {
            cancel: &cancel,
            counters: &counters,
            keep_min: 1_000,
            max_depth: usize::MAX,
            older_than: 0,
            denied: None,
        };
        let n = w.walk(&dir, "root".into());
        assert_eq!(n.bytes, 5_225);
        assert_eq!(n.files, 22);
        assert!(n.children.is_empty(), "sub folder below keep_min is folded");

        // As in elevated::measure (keep_min = u64::MAX), no folders are kept.
        let counters2 = Counters::default();
        let w2 = Walker {
            cancel: &cancel,
            counters: &counters2,
            keep_min: u64::MAX,
            max_depth: usize::MAX,
            older_than: 0,
            denied: None,
        };
        let n2 = w2.walk(&dir, "root".into());
        assert_eq!(n2.bytes, 5_225);
        assert_eq!(n2.files, 22);
        assert!(n2.children.is_empty());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn folds_beyond_max_depth_without_losing_totals() {
        let dir = std::env::temp_dir().join(format!("mopper-depth-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a/b/c")).unwrap();
        fs::create_dir_all(dir.join("empty")).unwrap();
        fs::write(dir.join("root.bin"), vec![0u8; 100]).unwrap();
        fs::write(dir.join("a/l1.bin"), vec![0u8; 200]).unwrap();
        fs::write(dir.join("a/b/l2.bin"), vec![0u8; 300]).unwrap();
        fs::write(dir.join("a/b/c/l3.bin"), vec![0u8; 400]).unwrap();

        let expected_newest = ["root.bin", "a/l1.bin", "a/b/l2.bin", "a/b/c/l3.bin"]
            .into_iter()
            .filter_map(|rel| fs::metadata(dir.join(rel)).ok()?.modified().ok())
            .filter_map(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .max()
            .unwrap_or(0);

        #[cfg(unix)]
        let blocked = {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.join("a/b/c/locked");
            fs::create_dir_all(&p).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o000)).unwrap();
            p
        };

        let cancel = AtomicBool::new(false);
        let counters = Counters::default();
        let w = Walker {
            cancel: &cancel,
            counters: &counters,
            keep_min: 1,
            max_depth: 2,
            older_than: 0,
            denied: None,
        };
        let n = w.walk(&dir, "root".into());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&blocked, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::remove_dir_all(&dir).unwrap();

        assert_eq!(n.bytes, 1_000);
        assert_eq!(n.files, 4);
        assert_eq!(n.newest, expected_newest);
        // Empty top-level folder is folded away; only "a" remains at depth 1.
        assert_eq!(n.children.len(), 1);
        assert_eq!(n.other_bytes, 100);
        let a = &n.children[0];
        assert_eq!(a.name, "a");
        // "b" at depth 2 is retained, while "c" at depth 3 is folded into b.other_bytes.
        assert_eq!(a.children.len(), 1);
        let b = &a.children[0];
        assert_eq!(b.name, "b");
        assert!(
            b.children.is_empty(),
            "depth 3 child must be folded at max_depth=2"
        );
        assert_eq!(b.bytes, 700);
        assert_eq!(b.other_bytes, 700);
        assert_eq!(b.files, 2);
        #[cfg(unix)]
        {
            assert_eq!(
                n.unreadable, 1,
                "unreadable count must bubble up from folded deep folders"
            );
            assert_eq!(b.unreadable, 1);
        }
    }

    #[test]
    fn preserves_root_name_and_totals_when_folding_all_or_bounded_depths() {
        let dir = std::env::temp_dir().join(format!("mopper-fold-names-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("alpha/beta/gamma")).unwrap();
        fs::create_dir_all(dir.join("delta/epsilon")).unwrap();
        fs::write(dir.join("root.bin"), vec![0u8; 100]).unwrap();
        fs::write(dir.join("alpha/a.bin"), vec![0u8; 200]).unwrap();
        fs::write(dir.join("alpha/beta/b.bin"), vec![0u8; 300]).unwrap();
        fs::write(dir.join("alpha/beta/gamma/c.bin"), vec![0u8; 400]).unwrap();
        fs::write(dir.join("delta/d.bin"), vec![0u8; 150]).unwrap();
        fs::write(dir.join("delta/epsilon/e.bin"), vec![0u8; 250]).unwrap();

        let cancel = AtomicBool::new(false);

        // max_depth = 0: root name is preserved, all descendants folded into other_bytes.
        let c_zero = Counters::default();
        let w_zero = Walker {
            cancel: &cancel,
            counters: &c_zero,
            keep_min: 1,
            max_depth: 0,
            older_than: 0,
            denied: None,
        };
        let n_zero = w_zero.walk(&dir, "root-zero".into());
        assert_eq!(n_zero.name, "root-zero");
        assert!(n_zero.children.is_empty());
        assert_eq!(n_zero.bytes, 1_400);
        assert_eq!(n_zero.other_bytes, 1_400);
        assert_eq!(n_zero.files, 6);
        assert_eq!(c_zero.bytes.load(Relaxed), 1_400);
        assert_eq!(c_zero.files.load(Relaxed), 6);
        assert_eq!(c_zero.dirs.load(Relaxed), 6);
        assert_eq!(c_zero.too_new.load(Relaxed), 0);

        // max_depth = 1: root and depth-1 children keep names; depth >= 2 folded.
        let c_one = Counters::default();
        let w_one = Walker {
            cancel: &cancel,
            counters: &c_one,
            keep_min: 1,
            max_depth: 1,
            older_than: 0,
            denied: None,
        };
        let n_one = w_one.walk(&dir, "root-one".into());
        assert_eq!(n_one.name, "root-one");
        assert_eq!(n_one.bytes, 1_400);
        assert_eq!(n_one.other_bytes, 100);
        assert_eq!(n_one.files, 6);
        assert_eq!(n_one.children.len(), 2);
        // Children are sorted descending by bytes: alpha (900) then delta (400).
        assert_eq!(n_one.children[0].name, "alpha");
        assert_eq!(n_one.children[0].bytes, 900);
        assert_eq!(n_one.children[0].other_bytes, 900);
        assert_eq!(n_one.children[0].files, 3);
        assert!(n_one.children[0].children.is_empty());
        assert_eq!(n_one.children[1].name, "delta");
        assert_eq!(n_one.children[1].bytes, 400);
        assert_eq!(n_one.children[1].other_bytes, 400);
        assert_eq!(n_one.children[1].files, 2);
        assert!(n_one.children[1].children.is_empty());

        // keep_min = u64::MAX: root name is preserved, all children folded regardless of max_depth.
        let c_max = Counters::default();
        let w_max = Walker {
            cancel: &cancel,
            counters: &c_max,
            keep_min: u64::MAX,
            max_depth: usize::MAX,
            older_than: 0,
            denied: None,
        };
        let n_max = w_max.walk(&dir, "root-max".into());
        assert_eq!(n_max.name, "root-max");
        assert!(n_max.children.is_empty());
        assert_eq!(n_max.bytes, 1_400);
        assert_eq!(n_max.other_bytes, 1_400);
        assert_eq!(n_max.files, 6);
        assert_eq!(c_max.bytes.load(Relaxed), 1_400);
        assert_eq!(c_max.files.load(Relaxed), 6);
        assert_eq!(c_max.dirs.load(Relaxed), 6);
        assert_eq!(c_max.too_new.load(Relaxed), 0);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn batches_too_new_across_multiple_directories() {
        let dir = std::env::temp_dir().join(format!("mopper-age-multi-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub1/nested")).unwrap();
        fs::create_dir_all(dir.join("sub2")).unwrap();

        let ten_days_ago =
            std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 86_400);
        let write_old = |path: PathBuf, len: usize| {
            fs::write(&path, vec![0u8; len]).unwrap();
            let f = fs::File::options().write(true).open(&path).unwrap();
            let times = fs::FileTimes::new().set_modified(ten_days_ago);
            #[cfg(windows)]
            let times = std::os::windows::fs::FileTimesExt::set_created(times, ten_days_ago);
            f.set_times(times).unwrap();
        };

        // Recent files across root, sub1, sub1/nested, and sub2.
        fs::write(dir.join("new_root.tmp"), vec![0u8; 110]).unwrap();
        fs::write(dir.join("sub1/new_a.tmp"), vec![0u8; 220]).unwrap();
        fs::write(dir.join("sub1/new_b.tmp"), vec![0u8; 330]).unwrap();
        fs::write(dir.join("sub1/nested/new_c.tmp"), vec![0u8; 440]).unwrap();
        fs::write(dir.join("sub2/new_d.tmp"), vec![0u8; 550]).unwrap();
        // Old files across sub1, sub1/nested, and sub2.
        write_old(dir.join("sub1/old_a.tmp"), 700);
        write_old(dir.join("sub1/nested/old_b.tmp"), 800);
        write_old(dir.join("sub2/old_c.tmp"), 900);

        let birth_known = fs::metadata(dir.join("sub1/old_a.tmp"))
            .and_then(|m| m.created())
            .is_ok();

        let cancel = AtomicBool::new(false);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let counters = Counters::default();
        let w = Walker {
            cancel: &cancel,
            counters: &counters,
            keep_min: 1,
            max_depth: 1,
            older_than: now - 7 * 86_400,
            denied: None,
        };
        let n = w.walk(&dir, "age-root".into());
        assert_eq!(n.name, "age-root");
        let recent_total = 110 + 220 + 330 + 440 + 550;
        let old_total = 700 + 800 + 900;
        let (exp_bytes, exp_files, exp_too_new) = match (cfg!(windows), birth_known) {
            (true, _) | (false, false) => (old_total, 3, recent_total),
            (false, true) => (0, 0, recent_total + old_total),
        };
        assert_eq!(n.bytes, exp_bytes);
        assert_eq!(n.files, exp_files);
        assert_eq!(counters.bytes.load(Relaxed), exp_bytes);
        assert_eq!(counters.files.load(Relaxed), exp_files);
        assert_eq!(counters.too_new.load(Relaxed), exp_too_new);
        assert_eq!(counters.dirs.load(Relaxed), 4);
        if exp_bytes > 0 {
            assert_eq!(n.children.len(), 2);
            assert_eq!(n.children[0].name, "sub1");
            assert_eq!(n.children[0].bytes, 1_500);
            assert_eq!(n.children[0].other_bytes, 1_500);
            assert!(n.children[0].children.is_empty());
            assert_eq!(n.children[1].name, "sub2");
            assert_eq!(n.children[1].bytes, 900);
        } else {
            assert!(n.children.is_empty());
        }

        // Control walk with older_than = 0 counts all files and leaves too_new at 0.
        let c_all = Counters::default();
        let w_all = Walker {
            cancel: &cancel,
            counters: &c_all,
            keep_min: 1,
            max_depth: usize::MAX,
            older_than: 0,
            denied: None,
        };
        let n_all = w_all.walk(&dir, "age-root".into());
        assert_eq!(n_all.bytes, recent_total + old_total);
        assert_eq!(n_all.files, 8);
        assert_eq!(c_all.too_new.load(Relaxed), 0);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn top_files_handles_empty_fewer_than_limit_ties_filters_and_zero_limit() {
        // Empty tracker and zero-limit tracker (zero capacity, never allocates).
        let empty = TopFiles::new(5);
        assert!(empty.into_vec().is_empty());

        let mut zero = TopFiles::new(0);
        assert_eq!(zero.items.capacity(), 0);
        let mut called = false;
        zero.push_if_top(999, || {
            called = true;
            "never".into()
        });
        assert!(!called);
        assert!(zero.into_vec().is_empty());

        // Fewer than five files remain sorted descending by size.
        let mut few = TopFiles::new(5);
        few.push_if_top(20, || "b.bin".into());
        few.push_if_top(50, || "c.bin".into());
        few.push_if_top(10, || "a.bin".into());
        assert_eq!(
            few.into_vec(),
            vec![
                ("c.bin".into(), 50),
                ("b.bin".into(), 20),
                ("a.bin".into(), 10),
            ]
        );

        // Ties: once full, equal or smaller sizes do not invoke the name closure.
        let mut ties = TopFiles::new(5);
        for i in 0..5 {
            ties.push_if_top(100, || format!("t{i}.bin"));
        }
        let mut skipped_tie_called = false;
        ties.push_if_top(100, || {
            skipped_tie_called = true;
            "tie_ignored.bin".into()
        });
        assert!(!skipped_tie_called, "equal-size entry must not allocate");
        ties.push_if_top(50, || {
            skipped_tie_called = true;
            "small_ignored.bin".into()
        });
        assert!(!skipped_tie_called, "smaller entry must not allocate");
        ties.push_if_top(250, || "bigger.bin".into());
        let got_ties = ties.into_vec();
        assert_eq!(got_ties.len(), 5);
        assert_eq!(got_ties[0], ("bigger.bin".into(), 250));
        assert!(got_ties[1..].iter().all(|(_, s)| *s == 100));

        // Filters out directories, links, and cloud placeholders via `consider`.
        let mut filtered = TopFiles::new(5);
        #[cfg(not(windows))]
        {
            use std::ffi::OsStr;
            let base = Entry {
                raw_name: OsStr::new("keep.bin"),
                is_dir: false,
                is_link: false,
                size: 40,
                mtime: 0,
                ctime: 0,
                cloud: false,
            };
            filtered.consider(&base);
            filtered.consider(&Entry {
                raw_name: OsStr::new("dir"),
                is_dir: true,
                size: 9_999,
                ..base
            });
            filtered.consider(&Entry {
                raw_name: OsStr::new("symlink.bin"),
                is_link: true,
                size: 9_999,
                ..base
            });
            filtered.consider(&Entry {
                raw_name: OsStr::new("onedrive.bin"),
                cloud: true,
                size: 9_999,
                ..base
            });
        }
        #[cfg(windows)]
        {
            let keep: Vec<u16> = "keep.bin".encode_utf16().collect();
            let dir_n: Vec<u16> = "dir".encode_utf16().collect();
            let link_n: Vec<u16> = "symlink.bin".encode_utf16().collect();
            let cloud_n: Vec<u16> = "onedrive.bin".encode_utf16().collect();
            let base = Entry {
                raw_name: &keep,
                is_dir: false,
                is_link: false,
                size: 40,
                mtime: 0,
                ctime: 0,
                cloud: false,
            };
            filtered.consider(&base);
            filtered.consider(&Entry {
                raw_name: &dir_n,
                is_dir: true,
                size: 9_999,
                ..base
            });
            filtered.consider(&Entry {
                raw_name: &link_n,
                is_link: true,
                size: 9_999,
                ..base
            });
            filtered.consider(&Entry {
                raw_name: &cloud_n,
                cloud: true,
                size: 9_999,
                ..base
            });
        }
        assert_eq!(filtered.into_vec(), vec![("keep.bin".into(), 40)]);
    }

    #[test]
    fn walk_with_top_files_captures_top_five_in_one_pass_for_large_flat_folder() {
        let dir = std::env::temp_dir().join(format!("mopper-top-flat-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();

        // 200 small direct files + 5 known largest direct files + a huge nested file.
        for i in 0..200 {
            fs::write(
                dir.join(format!("small_{i:03}.txt")),
                vec![0u8; (i % 17) + 1],
            )
            .unwrap();
        }
        let expected_top: Vec<(String, u64)> = vec![
            ("top_1.bin".into(), 50_000),
            ("top_2.bin".into(), 40_000),
            ("top_3.bin".into(), 30_000),
            ("top_4.bin".into(), 20_000),
            ("top_5.bin".into(), 10_000),
        ];
        for (name, sz) in &expected_top {
            fs::write(dir.join(name), vec![0u8; *sz as usize]).unwrap();
        }
        // Nested file is larger than all direct files, but must not appear in root top files.
        fs::write(dir.join("sub/nested_giant.bin"), vec![0u8; 90_000]).unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("sub/nested_giant.bin"), dir.join("link_giant.bin"))
            .unwrap();

        let listed_start = LISTED.lock().unwrap().len();
        let cancel = AtomicBool::new(false);
        let counters = Counters::default();
        let w = Walker {
            cancel: &cancel,
            counters: &counters,
            keep_min: 0,
            max_depth: usize::MAX,
            older_than: 0,
            denied: None,
        };
        let (node, top) = w.walk_with_top_files(&dir, "flat".into(), 5);
        let root_listings = LISTED.lock().unwrap()[listed_start..]
            .iter()
            .filter(|p| p.as_path() == dir.as_path())
            .count();

        fs::remove_dir_all(&dir).unwrap();

        assert_eq!(root_listings, 1, "root must be listed exactly once");
        assert_eq!(top, expected_top);
        assert_eq!(node.files, 206);
        assert_eq!(node.children.len(), 1);
        assert_eq!(node.children[0].name, "sub");
    }

    #[test]
    fn walk_excluding_skips_subtrees_handles_mixed_case_root_and_empty_skip() {
        let dir =
            std::env::temp_dir().join(format!("mopper-walk-excluding-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("KeepDir")).unwrap();
        fs::create_dir_all(dir.join("SkipCache/nested")).unwrap();
        fs::create_dir_all(dir.join("MixedCaseDir/inner")).unwrap();

        fs::write(dir.join("keep.bin"), vec![0u8; 100]).unwrap();
        fs::write(dir.join("KeepDir/file.bin"), vec![0u8; 250]).unwrap();
        fs::write(dir.join("SkipCache/nested/deep.bin"), vec![0u8; 5_000]).unwrap();
        fs::write(dir.join("MixedCaseDir/inner/blob.bin"), vec![0u8; 3_000]).unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("KeepDir"), dir.join("link_to_keep")).unwrap();

        let cancel = AtomicBool::new(false);

        // 1. Empty skip set matches Walker::walk.
        let empty = HashSet::new();
        let counters_empty = Counters::default();
        let w_empty = Walker {
            cancel: &cancel,
            counters: &counters_empty,
            keep_min: 0,
            max_depth: usize::MAX,
            older_than: 0,
            denied: None,
        };
        let full = w_empty.walk_excluding(&dir, "root".into(), &empty);
        assert_eq!(full.bytes, 8_350);
        assert_eq!(full.files, 4);
        assert_eq!(full.children.len(), 3);

        // 2. Skip SkipCache and MixedCaseDir (using mixed-case + trailing slash).
        let mut skip = HashSet::new();
        skip.insert(crate::platform::norm(&dir.join("SkipCache")));
        skip.insert(crate::platform::norm(&dir.join("mIxEdCaSeDiR/")));

        let listed_start = LISTED.lock().unwrap().len();
        let counters_skip = Counters::default();
        let w_skip = Walker {
            cancel: &cancel,
            counters: &counters_skip,
            keep_min: 0,
            max_depth: usize::MAX,
            older_than: 0,
            denied: None,
        };
        let pruned = w_skip.walk_excluding(&dir, "root".into(), &skip);
        let listed_paths: Vec<PathBuf> = LISTED.lock().unwrap()[listed_start..]
            .iter()
            .filter(|p| crate::platform::is_within(p, &dir))
            .cloned()
            .collect();

        assert_eq!(pruned.bytes, 350);
        assert_eq!(pruned.files, 2);
        assert_eq!(pruned.children.len(), 1);
        assert_eq!(pruned.children[0].name, "KeepDir");
        assert_eq!(counters_skip.dirs.load(Relaxed), 2);
        assert!(
            !listed_paths
                .iter()
                .any(|p| crate::platform::is_within(p, &dir.join("SkipCache"))
                    || crate::platform::is_within(p, &dir.join("MixedCaseDir"))),
            "skipped subtrees must never be listed: {:?}",
            listed_paths
        );

        // 3. Skipping the root path itself skips list_dir and returns an empty node.
        let mut skip_root = HashSet::new();
        skip_root.insert(crate::platform::norm(&dir));
        let listed_root_start = LISTED.lock().unwrap().len();
        let counters_root = Counters::default();
        let w_root = Walker {
            cancel: &cancel,
            counters: &counters_root,
            keep_min: 0,
            max_depth: usize::MAX,
            older_than: 0,
            denied: None,
        };
        let empty_root = w_root.walk_excluding(&dir, "root".into(), &skip_root);
        let listed_root_paths: Vec<PathBuf> = LISTED.lock().unwrap()[listed_root_start..]
            .iter()
            .filter(|p| crate::platform::is_within(p, &dir))
            .cloned()
            .collect();

        fs::remove_dir_all(&dir).unwrap();

        assert!(
            listed_root_paths.is_empty(),
            "root in skip set must not be listed: {:?}",
            listed_root_paths
        );
        assert_eq!(empty_root.bytes, 0);
        assert_eq!(empty_root.files, 0);
        assert!(empty_root.children.is_empty());
        assert_eq!(counters_root.dirs.load(Relaxed), 0);
    }

    #[test]
    fn keep_min_zero_keeps_depth_zero_empty_children_and_folds_deeper_empty_readable_subfolders() {
        let dir = std::env::temp_dir().join(format!("mopper-zero-fold-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("empty_direct")).unwrap();
        fs::create_dir_all(dir.join("parent/deep_empty")).unwrap();
        fs::create_dir_all(dir.join("parent/deep_nested_empty/leaf")).unwrap();
        fs::create_dir_all(dir.join("parent/deep_small")).unwrap();
        fs::write(dir.join("parent/file.bin"), vec![0u8; 512]).unwrap();
        fs::write(dir.join("parent/deep_small/tiny.bin"), vec![0u8; 128]).unwrap();

        #[cfg(unix)]
        let locked = {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.join("parent/deep_locked");
            fs::create_dir_all(&p).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o000)).unwrap();
            p
        };

        let cancel = AtomicBool::new(false);
        let counters = Counters::default();
        let w = Walker {
            cancel: &cancel,
            counters: &counters,
            keep_min: 0,
            max_depth: usize::MAX,
            older_than: 0,
            denied: None,
        };
        let root = w.walk(&dir, "root".into());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::remove_dir_all(&dir).unwrap();

        assert_eq!(root.bytes, 640);
        assert_eq!(root.files, 2);
        assert!(
            root.child("empty_direct").is_some(),
            "depth-0 empty direct child must stay visible"
        );
        let parent = root.child("parent").expect("parent must be kept");
        assert_eq!(parent.bytes, 640);
        assert_eq!(parent.files, 2);
        assert!(
            parent.child("deep_small").is_some(),
            "non-empty depth >= 1 subfolder must be kept"
        );
        assert!(
            parent.child("deep_empty").is_none(),
            "0-byte readable depth >= 1 subfolder must be folded"
        );
        assert!(
            parent.child("deep_nested_empty").is_none(),
            "nested 0-byte readable depth >= 1 subfolder must be folded"
        );
        #[cfg(unix)]
        {
            assert_eq!(root.unreadable, 1);
            assert_eq!(parent.unreadable, 1);
            let deep_locked = parent
                .child("deep_locked")
                .expect("unreadable 0-byte depth >= 1 subfolder must be kept");
            assert_eq!(deep_locked.unreadable, 1);
            assert!(deep_locked.denied);
        }
    }

    #[test]
    fn largest_files_min_heap_keeps_top_n_above_threshold() {
        let dir = std::env::temp_dir().join(format!("mopper-largest-heap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();

        // Below threshold (500 bytes): ignored for largest files, still counted in totals.
        fs::write(dir.join("tiny.txt"), vec![0u8; 400]).unwrap();
        // Above threshold (500 bytes): 5 files, limit = 3 -> keep top 3 descending.
        fs::write(dir.join("a.bin"), vec![0u8; 600]).unwrap();
        fs::write(dir.join("sub/b.mp4"), vec![0u8; 1_500]).unwrap();
        fs::write(dir.join("c.zip"), vec![0u8; 900]).unwrap();
        fs::write(dir.join("sub/d.iso"), vec![0u8; 2_000]).unwrap();
        fs::write(dir.join("e.pdf"), vec![0u8; 1_100]).unwrap();

        let cancel = AtomicBool::new(false);
        let counters = Counters::default();
        let res = scan_largest_files_and_types(&dir, 500, 3, &cancel, &counters).unwrap();
        fs::remove_dir_all(&dir).unwrap();

        assert!(!res.cancelled);
        assert_eq!(res.total_files, 6);
        assert_eq!(res.total_bytes, 6_500);
        assert_eq!(counters.files.load(Relaxed), 6);
        assert_eq!(res.files.len(), 3);
        assert_eq!(res.files[0].size, 2_000);
        assert!(res.files[0].path.ends_with("d.iso"));
        assert_eq!(res.files[1].size, 1_500);
        assert!(res.files[1].path.ends_with("b.mp4"));
        assert_eq!(res.files[2].size, 1_100);
        assert!(res.files[2].path.ends_with("e.pdf"));
    }

    #[test]
    fn largest_files_groups_extensions_case_insensitively_and_by_category() {
        let dir = std::env::temp_dir().join(format!("mopper-largest-ext-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        fs::write(dir.join("clip1.MP4"), vec![0u8; 1_000]).unwrap();
        fs::write(dir.join("clip2.mp4"), vec![0u8; 2_000]).unwrap();
        fs::write(dir.join("archive.ZIP"), vec![0u8; 1_500]).unwrap();
        fs::write(dir.join("README"), vec![0u8; 500]).unwrap();
        fs::write(dir.join(".gitignore"), vec![0u8; 250]).unwrap();

        let cancel = AtomicBool::new(false);
        let counters = Counters::default();
        let res = scan_largest_files_and_types(&dir, 5_000, 50, &cancel, &counters).unwrap();
        fs::remove_dir_all(&dir).unwrap();

        assert!(res.files.is_empty(), "none met 5000-byte threshold");
        assert_eq!(res.total_files, 5);
        assert_eq!(res.total_bytes, 5_250);

        let mp4 = res
            .extensions
            .iter()
            .find(|e| e.ext == "mp4")
            .expect("merged .MP4 and .mp4");
        assert_eq!(mp4.bytes, 3_000);
        assert_eq!(mp4.files, 2);

        let no_ext = res
            .extensions
            .iter()
            .find(|e| e.ext.is_empty())
            .expect("no-extension bucket");
        assert_eq!(no_ext.bytes, 750);
        assert_eq!(no_ext.files, 2);

        assert_eq!(res.categories[0].category, FileCategory::Videos);
        assert_eq!(res.categories[0].bytes, 3_000);
        assert_eq!(res.categories[1].category, FileCategory::ArchivesAndImages);
        assert_eq!(res.categories[1].bytes, 1_500);
        assert_eq!(res.categories[2].category, FileCategory::Other);
        assert_eq!(res.categories[2].bytes, 750);
    }

    #[test]
    fn largest_files_excludes_links_and_cloud_placeholders() {
        let mut collector = LargestFilesCollector::new(100, 10);
        let dir = Path::new("/virtual");

        #[cfg(not(windows))]
        let make_entry = |name: &'static str, size: u64, is_link: bool, cloud: bool| Entry {
            raw_name: std::ffi::OsStr::new(name),
            is_dir: false,
            is_link,
            size,
            mtime: 0,
            ctime: 0,
            cloud,
        };
        #[cfg(windows)]
        let names: Vec<Vec<u16>> = ["local.mp4", "cloud.mp4", "link.mp4"]
            .iter()
            .map(|s| s.encode_utf16().collect())
            .collect();

        #[cfg(not(windows))]
        {
            collector.consider_entry(dir, &make_entry("local.mp4", 1_000, false, false));
            collector.consider_entry(dir, &make_entry("cloud.mp4", 9_000, false, true));
            collector.consider_entry(dir, &make_entry("link.mp4", 8_000, true, false));
        }
        #[cfg(windows)]
        {
            let e_local = Entry {
                raw_name: &names[0],
                is_dir: false,
                is_link: false,
                size: 1_000,
                mtime: 0,
                ctime: 0,
                cloud: false,
            };
            let e_cloud = Entry {
                raw_name: &names[1],
                is_dir: false,
                is_link: false,
                size: 9_000,
                mtime: 0,
                ctime: 0,
                cloud: true,
            };
            let e_link = Entry {
                raw_name: &names[2],
                is_dir: false,
                is_link: true,
                size: 8_000,
                mtime: 0,
                ctime: 0,
                cloud: false,
            };
            collector.consider_entry(dir, &e_local);
            collector.consider_entry(dir, &e_cloud);
            collector.consider_entry(dir, &e_link);
        }

        let res = collector.into_result(false);
        assert_eq!(res.total_files, 1);
        assert_eq!(res.total_bytes, 1_000);
        assert_eq!(res.cloud_files_skipped, 1);
        assert_eq!(res.files.len(), 1);
        assert!(res.files[0].path.ends_with("local.mp4"));
    }

    #[test]
    fn largest_files_obeys_cooperative_cancellation() {
        let dir =
            std::env::temp_dir().join(format!("mopper-largest-cancel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/big.bin"), vec![0u8; 1_000]).unwrap();

        let cancel = AtomicBool::new(true);
        let counters = Counters::default();
        let res = scan_largest_files_and_types(&dir, 100, 50, &cancel, &counters).unwrap();
        fs::remove_dir_all(&dir).unwrap();

        assert!(res.cancelled);
        assert_eq!(res.total_files, 0);
        assert_eq!(counters.dirs.load(Relaxed), 0);
    }

    #[test]
    fn utf16_ext_lower_handles_ascii_unicode_edge_cases_and_surrogates() {
        let ext_of = |s: &str| -> Option<String> {
            let wide: Vec<u16> = s.encode_utf16().collect();
            with_ext_lower_utf16(&wide, |ext| ext.map(str::to_owned))
        };

        assert_eq!(ext_of("video.mp4").as_deref(), Some("mp4"));
        assert_eq!(ext_of("CLIP.MP4").as_deref(), Some("mp4"));
        assert_eq!(ext_of("archive.tar.GZ").as_deref(), Some("gz"));
        assert_eq!(ext_of(".env.LOCAL").as_deref(), Some("local"));
        assert_eq!(ext_of("README"), None);
        assert_eq!(ext_of(""), None);
        assert_eq!(ext_of("."), None);
        assert_eq!(ext_of(".."), None);
        assert_eq!(ext_of(".gitignore"), None);
        assert_eq!(ext_of("file."), None);

        // Exact stack buffer boundary (32) and heap fallback (33).
        let ext32 = "A".repeat(EXT_STACK_LEN);
        let ext33 = "B".repeat(EXT_STACK_LEN + 1);
        assert_eq!(
            ext_of(&format!("name.{ext32}")).as_deref(),
            Some("a".repeat(EXT_STACK_LEN).as_str())
        );
        assert_eq!(
            ext_of(&format!("name.{ext33}")).as_deref(),
            Some("b".repeat(EXT_STACK_LEN + 1).as_str())
        );

        // Non-ASCII extensions decode and lowercase via UTF-16 lossy fallback.
        assert_eq!(ext_of("doc.Ü").as_deref(), Some("ü"));
        assert_eq!(ext_of("doc.日本語").as_deref(), Some("日本語"));

        // Unpaired surrogate in prefix does not affect ASCII extension extraction.
        let bad_prefix: Vec<u16> = vec![0xD800, b'.' as u16, b'P' as u16, b'D' as u16, b'F' as u16];
        assert_eq!(
            with_ext_lower_utf16(&bad_prefix, |ext| ext.map(str::to_owned)).as_deref(),
            Some("pdf")
        );

        // Unpaired surrogate in extension maps to U+FFFD, matching String::from_utf16_lossy.
        let bad_ext: Vec<u16> = vec![b'f' as u16, b'.' as u16, 0xD800, b'X' as u16];
        assert_eq!(
            with_ext_lower_utf16(&bad_ext, |ext| ext.map(str::to_owned)).as_deref(),
            Some("\u{FFFD}x")
        );
    }

    #[test]
    fn largest_files_parallel_matches_serial_with_ties_nested_dirs_and_unreadable() {
        let dir =
            std::env::temp_dir().join(format!("mopper-largest-parity-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        for branch in ["branch_c", "branch_a", "branch_b", "branch_d"] {
            fs::create_dir_all(dir.join(branch).join("sub1/deep")).unwrap();
            fs::create_dir_all(dir.join(branch).join("sub2")).unwrap();
            // Same-size tie candidates across every branch at the heap boundary.
            fs::write(dir.join(branch).join("tie.BIN"), vec![0u8; 1_000]).unwrap();
            fs::write(dir.join(branch).join("sub1/clip.MP4"), vec![0u8; 700]).unwrap();
            fs::write(dir.join(branch).join("sub1/deep/note.TXT"), vec![0u8; 300]).unwrap();
            fs::write(dir.join(branch).join("sub2/.gitignore"), vec![0u8; 120]).unwrap();
            fs::write(dir.join(branch).join("sub2/README"), vec![0u8; 80]).unwrap();
            fs::write(dir.join(branch).join("sub2/trailing."), vec![0u8; 50]).unwrap();
        }
        // One strictly larger file in branch_d to ensure it always ranks #1.
        fs::write(dir.join("branch_d/sub2/biggest.ISO"), vec![0u8; 2_500]).unwrap();

        #[cfg(unix)]
        let locked = {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.join("branch_b/locked");
            fs::create_dir_all(&p).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o000)).unwrap();
            p
        };

        // Serial reference walk using LargestFilesCollector directly.
        let mut serial_collector = LargestFilesCollector::new(500, 3);
        let mut stack = vec![dir.clone()];
        while let Some(cur) = stack.pop() {
            let res = list_dir(&cur, &mut |e| {
                if e.is_link {
                    return;
                }
                if e.is_dir {
                    stack.push(e.join_to(&cur));
                    return;
                }
                serial_collector.consider_entry(&cur, &e);
            });
            if res.is_err() {
                serial_collector.unreadable_dirs += 1;
            }
        }
        let serial = serial_collector.into_result(false);

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let cancel = AtomicBool::new(false);
        let counters = Counters::default();
        let parallel = pool
            .install(|| scan_largest_files_and_types(&dir, 500, 3, &cancel, &counters))
            .unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::remove_dir_all(&dir).unwrap();

        assert_eq!(parallel, serial);
        assert_eq!(parallel.files.len(), 3);
        assert_eq!(parallel.files[0].size, 2_500);
        assert!(parallel.files[0]
            .path
            .ends_with("branch_d/sub2/biggest.ISO"));
        // Size ties (1_000) break deterministically by lexicographically smallest path.
        assert_eq!(parallel.files[1].size, 1_000);
        assert!(parallel.files[1].path.ends_with("branch_a/tie.BIN"));
        assert_eq!(parallel.files[2].size, 1_000);
        assert!(parallel.files[2].path.ends_with("branch_b/tie.BIN"));
        assert_eq!(counters.files.load(Relaxed), serial.total_files);
        assert_eq!(counters.bytes.load(Relaxed), serial.total_bytes);
        #[cfg(unix)]
        {
            assert_eq!(parallel.unreadable_dirs, 1);
            assert_eq!(counters.denied.load(Relaxed), 1);
        }
    }

    #[test]
    fn largest_files_merge_enforces_extension_cap_and_order_independent_ties() {
        let mut a = LargestFilesCollector::new(100, 2);
        let mut b = LargestFilesCollector::new(100, 2);

        // Fill `a` to MAX_TRACKED_EXTENSIONS distinct extensions, plus 1 overflow.
        for i in 0..=MAX_TRACKED_EXTENSIONS {
            let ext = format!("e{i:04}");
            a.record_ext_lower(Some(&ext), 10);
            a.total_files += 1;
            a.total_bytes += 10;
        }
        // `b` overlaps on `e0000` (must accumulate into existing key) and adds
        // two brand-new extensions (must fold into overflow during merge).
        b.record_ext_lower(Some("e0000"), 5_000);
        b.record_ext_lower(Some("new_ext_1"), 2_000);
        b.record_ext_lower(Some("new_ext_2"), 3_000);
        b.total_files += 3;
        b.total_bytes += 10_000;

        a.merge(b);
        assert_eq!(a.ext_totals.len(), MAX_TRACKED_EXTENSIONS);
        let res = a.into_result(false);
        assert_eq!(res.extensions[0].ext, "e0000");
        assert_eq!(res.extensions[0].bytes, 5_010);
        assert_eq!(res.extensions[0].files, 2);
        let other = res
            .extensions
            .iter()
            .find(|e| e.ext == "other")
            .expect("overflow extensions must fold into other");
        assert_eq!(other.bytes, 5_010);
        assert_eq!(other.files, 3);

        // Order-independent size tie-breaking across merge directions.
        let build = |paths: &[&str]| {
            let mut c = LargestFilesCollector::new(100, 2);
            for p in paths {
                c.push_heap_file(HeapFile {
                    size: 500,
                    path: PathBuf::from(p),
                });
            }
            c
        };
        let mut ab = build(&["/z.bin", "/c.bin"]);
        ab.merge(build(&["/b.bin", "/a.bin"]));
        let mut ba = build(&["/b.bin", "/a.bin"]);
        ba.merge(build(&["/z.bin", "/c.bin"]));
        assert_eq!(ab.into_result(false).files, ba.into_result(false).files);
    }

    #[test]
    fn largest_files_parallel_cancellation_stops_without_hanging() {
        let dir =
            std::env::temp_dir().join(format!("mopper-largest-par-cancel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for i in 0..8 {
            fs::create_dir_all(dir.join(format!("d{i}/sub"))).unwrap();
            fs::write(dir.join(format!("d{i}/sub/f.bin")), vec![0u8; 200]).unwrap();
        }

        let cancel = AtomicBool::new(true);
        let counters = Counters::default();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let res = pool
            .install(|| scan_largest_files_and_types(&dir, 100, 10, &cancel, &counters))
            .unwrap();
        fs::remove_dir_all(&dir).unwrap();

        assert!(res.cancelled);
        assert_eq!(res.total_files, 0);
        assert_eq!(counters.dirs.load(Relaxed), 0);
    }

    #[test]
    fn largest_files_reuses_worker_collectors_and_handles_non_rayon_caller() {
        let dir = std::env::temp_dir().join(format!(
            "mopper-largest-worker-reuse-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);

        // Build a branching tree with 3^4 = 81 leaf directories (121 total dirs,
        // 40 internal branching directories — far more than the 4 worker threads).
        fn populate(base: &Path, depth: usize, seed: usize) {
            fs::create_dir_all(base).unwrap();
            let size = 100 + ((seed * 37) % 1_500);
            let ext = match seed % 4 {
                0 => "mp4",
                1 => "bin",
                2 => "txt",
                _ => "log",
            };
            fs::write(base.join(format!("f_{seed}.{ext}")), vec![0u8; size]).unwrap();
            if depth == 0 {
                return;
            }
            for i in 0..3 {
                populate(&base.join(format!("d{i}")), depth - 1, seed * 3 + i + 1);
            }
        }
        populate(&dir, 4, 0);

        // Serial reference walk using LargestFilesCollector directly.
        let mut serial_collector = LargestFilesCollector::new(500, 10);
        let mut stack = vec![dir.clone()];
        while let Some(cur) = stack.pop() {
            let res = list_dir(&cur, &mut |e| {
                if e.is_link {
                    return;
                }
                if e.is_dir {
                    stack.push(e.join_to(&cur));
                    return;
                }
                serial_collector.consider_entry(&cur, &e);
            });
            if res.is_err() {
                serial_collector.unreadable_dirs += 1;
            }
        }
        let serial = serial_collector.into_result(false);

        // 1. Inside a 4-thread Rayon pool: collector creations stay bounded by
        // worker thread count (<= 4), not branching directory count (40).
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let cancel = AtomicBool::new(false);
        let counters = Counters::default();
        let (created_in_pool, pooled_walk_res) = pool.install(|| {
            let collectors = WorkerCollectors::new(500, 10);
            walk_largest_dir(&dir, &collectors, &cancel, &counters);
            let created = collectors.created_count();
            (created, collectors.into_merged().into_result(false))
        });
        assert!(
            (1..=4).contains(&created_in_pool),
            "expected 1..=4 collectors for 4-thread pool, got {created_in_pool}"
        );
        assert_eq!(pooled_walk_res, serial);

        // 2. Public entry point inside pool.install matches serial reference.
        let counters_pool = Counters::default();
        let res_in_pool = pool
            .install(|| scan_largest_files_and_types(&dir, 500, 10, &cancel, &counters_pool))
            .unwrap();
        assert_eq!(res_in_pool, serial);
        assert_eq!(counters_pool.files.load(Relaxed), serial.total_files);
        assert_eq!(counters_pool.bytes.load(Relaxed), serial.total_bytes);

        // 3. Public entry point from a non-Rayon thread (uses fallback slot for
        // root and global pool slots for parallel branches) also matches serial.
        let counters_non_rayon = Counters::default();
        let res_non_rayon =
            scan_largest_files_and_types(&dir, 500, 10, &cancel, &counters_non_rayon).unwrap();
        assert_eq!(res_non_rayon, serial);
        assert_eq!(counters_non_rayon.files.load(Relaxed), serial.total_files);
        assert_eq!(counters_non_rayon.bytes.load(Relaxed), serial.total_bytes);

        // 4. Immediate cancellation creates zero worker collectors.
        let cancel_now = AtomicBool::new(true);
        let counters_cancel = Counters::default();
        let (created_cancelled, res_cancelled) = pool.install(|| {
            let collectors = WorkerCollectors::new(500, 10);
            walk_largest_dir(&dir, &collectors, &cancel_now, &counters_cancel);
            let created = collectors.created_count();
            (created, collectors.into_merged().into_result(true))
        });
        assert_eq!(created_cancelled, 0);
        assert!(res_cancelled.cancelled);
        assert_eq!(res_cancelled.total_files, 0);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn top_files_consider_cloud_tracks_only_cloud_files() {
        let mut local = TopFiles::new(2);
        let mut cloud = TopFiles::new(2);
        #[cfg(not(windows))]
        {
            use std::ffi::OsStr;
            let entries = [
                Entry {
                    raw_name: OsStr::new("local.bin"),
                    is_dir: false,
                    is_link: false,
                    size: 5_000,
                    mtime: 0,
                    ctime: 0,
                    cloud: false,
                },
                Entry {
                    raw_name: OsStr::new("cloud_small.zip"),
                    is_dir: false,
                    is_link: false,
                    size: 1_000,
                    mtime: 0,
                    ctime: 0,
                    cloud: true,
                },
                Entry {
                    raw_name: OsStr::new("cloud_big.zip"),
                    is_dir: false,
                    is_link: false,
                    size: 9_000,
                    mtime: 0,
                    ctime: 0,
                    cloud: true,
                },
                Entry {
                    raw_name: OsStr::new("cloud_mid.zip"),
                    is_dir: false,
                    is_link: false,
                    size: 4_000,
                    mtime: 0,
                    ctime: 0,
                    cloud: true,
                },
                Entry {
                    raw_name: OsStr::new("cloud_dir"),
                    is_dir: true,
                    is_link: false,
                    size: 99_000,
                    mtime: 0,
                    ctime: 0,
                    cloud: true,
                },
            ];
            for e in &entries {
                local.consider(e);
                cloud.consider_cloud(e);
            }
        }
        #[cfg(windows)]
        {
            let names: Vec<Vec<u16>> = [
                "local.bin",
                "cloud_small.zip",
                "cloud_big.zip",
                "cloud_mid.zip",
                "cloud_dir",
            ]
            .iter()
            .map(|s| s.encode_utf16().collect())
            .collect();
            let specs = [
                (0usize, false, false, 5_000u64, false),
                (1, false, false, 1_000, true),
                (2, false, false, 9_000, true),
                (3, false, false, 4_000, true),
                (4, true, false, 99_000, true),
            ];
            for (idx, is_dir, is_link, size, is_cloud) in specs {
                let e = Entry {
                    raw_name: &names[idx],
                    is_dir,
                    is_link,
                    size,
                    mtime: 0,
                    ctime: 0,
                    cloud: is_cloud,
                };
                local.consider(&e);
                cloud.consider_cloud(&e);
            }
        }
        assert_eq!(local.into_vec(), vec![("local.bin".into(), 5_000)]);
        assert_eq!(
            cloud.into_vec(),
            vec![
                ("cloud_big.zip".into(), 9_000),
                ("cloud_mid.zip".into(), 4_000),
            ]
        );
    }

    #[test]
    fn rollup_child_preserves_cloud_totals_across_folded_and_retained_subfolders() {
        // Drive-scan threshold (keep_min = 1 MiB): cloud-only child has 0 local bytes,
        // so it folds into parent while rolling up cloud_files and cloud_bytes.
        let mut drive_parent = DirNode {
            name: "OneDrive".into(),
            bytes: 2_000_000,
            files: 2,
            ..Default::default()
        };
        let folded_cloud_child = DirNode {
            name: "Archive".into(),
            bytes: 0,
            files: 12,
            cloud_files: 12,
            cloud_bytes: 5_000_000_000,
            ..Default::default()
        };
        let folded_mixed_child = DirNode {
            name: "Notes".into(),
            bytes: 100_000,
            files: 4,
            cloud_files: 3,
            cloud_bytes: 750_000_000,
            ..Default::default()
        };
        rollup_child(&mut drive_parent, folded_cloud_child, 0, 3, 1 << 20);
        rollup_child(&mut drive_parent, folded_mixed_child, 0, 3, 1 << 20);

        assert!(drive_parent.children.is_empty());
        assert_eq!(drive_parent.bytes, 2_100_000);
        assert_eq!(drive_parent.other_bytes, 100_000);
        assert_eq!(drive_parent.files, 18);
        assert_eq!(drive_parent.cloud_files, 15);
        assert_eq!(drive_parent.cloud_bytes, 5_750_000_000);

        // Inspect mode (keep_min = 0, depth = 1): cloud-only subfolder is retained.
        let mut inspect_parent = DirNode {
            name: "OneDrive".into(),
            ..Default::default()
        };
        let deep_cloud_child = DirNode {
            name: "Photos".into(),
            bytes: 0,
            files: 5,
            cloud_files: 5,
            cloud_bytes: 1_200_000_000,
            ..Default::default()
        };
        rollup_child(&mut inspect_parent, deep_cloud_child, 1, usize::MAX, 0);
        assert_eq!(inspect_parent.children.len(), 1);
        assert_eq!(inspect_parent.children[0].name, "Photos");
        assert_eq!(inspect_parent.bytes, 0);
        assert_eq!(inspect_parent.cloud_files, 5);
        assert_eq!(inspect_parent.cloud_bytes, 1_200_000_000);
    }

    mod largest_files_root_errors {
        use super::*;

        #[test]
        fn missing_root_returns_not_found_error() {
            let missing = std::env::temp_dir().join(format!(
                "mopper-largest-missing-root-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&missing);

            let cancel = AtomicBool::new(false);
            let counters = Counters::default();
            let err = scan_largest_files_and_types(&missing, 100, 10, &cancel, &counters)
                .expect_err("missing root must return an io::Error");

            assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
            assert_eq!(counters.dirs.load(Relaxed), 0);
            assert_eq!(counters.denied.load(Relaxed), 0);
        }

        #[cfg(unix)]
        #[test]
        fn unreadable_root_returns_permission_denied_error() {
            use std::os::unix::fs::PermissionsExt;

            let dir = std::env::temp_dir().join(format!(
                "mopper-largest-unreadable-root-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();

            let cancel = AtomicBool::new(false);
            let counters = Counters::default();
            let res = scan_largest_files_and_types(&dir, 100, 10, &cancel, &counters);

            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
            fs::remove_dir_all(&dir).unwrap();

            let err = res.expect_err("unreadable root must return an io::Error");
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
            assert_eq!(counters.dirs.load(Relaxed), 0);
            assert_eq!(counters.denied.load(Relaxed), 0);
        }

        #[cfg(unix)]
        #[test]
        fn unreadable_nested_subfolder_stays_counted_and_returns_ok() {
            use std::os::unix::fs::PermissionsExt;

            let dir = std::env::temp_dir().join(format!(
                "mopper-largest-unreadable-nested-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            let locked = dir.join("locked");
            fs::create_dir_all(&locked).unwrap();
            fs::write(dir.join("visible.bin"), vec![0u8; 256]).unwrap();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

            let cancel = AtomicBool::new(false);
            let counters = Counters::default();
            let res = scan_largest_files_and_types(&dir, 100, 10, &cancel, &counters);

            fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
            fs::remove_dir_all(&dir).unwrap();

            let scan = res.expect("readable root with unreadable subfolder must succeed");
            assert!(!scan.cancelled);
            assert_eq!(scan.total_files, 1);
            assert_eq!(scan.total_bytes, 256);
            assert_eq!(scan.unreadable_dirs, 1);
            assert_eq!(counters.denied.load(Relaxed), 1);
        }

        #[test]
        fn cancelled_missing_root_returns_ok_cancelled_without_error() {
            let missing = std::env::temp_dir().join(format!(
                "mopper-largest-cancelled-missing-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&missing);

            let cancel = AtomicBool::new(true);
            let counters = Counters::default();
            let scan = scan_largest_files_and_types(&missing, 100, 10, &cancel, &counters)
                .expect("cancelled scan must not return a root read error");

            assert!(scan.cancelled);
            assert_eq!(scan.total_files, 0);
            assert_eq!(counters.dirs.load(Relaxed), 0);
        }
    }
}
