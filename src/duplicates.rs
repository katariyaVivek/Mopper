//! On-demand, strictly read-only duplicate large file scanner.
//!
//! Finds identical local files strictly over 50 MiB on a selected drive using a
//! four-stage pipeline with zero external crate dependencies:
//!
//! 1. **Walk & size bucketing:** parallel `walk::list_dir` traversal that avoids
//!    per-file heap allocations and per-file syscalls for files at or below the
//!    threshold, skipping symlinks/junctions and cloud-only placeholders.
//! 2. **Hard-link & safety verification:** queries `platform::query_file_allocation`
//!    per candidate in multi-file size buckets so hard links to the same file
//!    count as one copy, cloud-only placeholders and links are never opened, and
//!    files without available identity never claim extra space.
//! 3. **Partial content fingerprint:** re-checks `platform::query_file_allocation`
//!    immediately before reading the first 64 KiB and last 64 KiB into a reusable
//!    buffer, discarding singletons.
//! 4. **Full byte-for-byte verification:** compares remaining candidates byte for
//!    byte in 256 KiB chunks using two large reusable buffers, checking `cancel`
//!    and calling `pace::obey()` between chunks, and confirming exact file size.
//!    Files are never called identical from size or partial hashes alone.

use crate::pace;
use crate::platform::{self, FileAllocation};
use crate::walk;
use rayon::prelude::*;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::Mutex;

/// Minimum file size threshold (50 MiB). Only files strictly larger than this
/// (`size > DUPLICATE_MIN_BYTES`) are considered.
pub const DUPLICATE_MIN_BYTES: u64 = 50 * 1024 * 1024;

/// Bytes sampled from both the head and the tail in Stage 3.
const PARTIAL_SAMPLE_BYTES: usize = 64 * 1024;

/// Chunk size for reusable buffers in Stage 4 byte-for-byte comparison.
const COMPARE_BUF_BYTES: usize = 256 * 1024;

/// Current stage of an in-progress duplicate scan, for live UI status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DuplicateStage {
    Walking = 0,
    CheckingLinks = 1,
    Comparing = 2,
}

impl DuplicateStage {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::CheckingLinks,
            2 => Self::Comparing,
            _ => Self::Walking,
        }
    }
}

/// Shared atomic progress counters updated by the duplicate scanner worker.
#[derive(Default)]
pub struct DuplicateProgress {
    pub scanned_files: AtomicU64,
    pub compared_files: AtomicU64,
    pub stage: AtomicU8,
}

impl DuplicateProgress {
    pub fn stage(&self) -> DuplicateStage {
        DuplicateStage::from_u8(self.stage.load(Relaxed))
    }

    fn set_stage(&self, stage: DuplicateStage) {
        self.stage.store(stage as u8, Relaxed);
    }
}

/// A group of two or more byte-for-byte identical files strictly over the threshold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateGroup {
    pub size: u64,
    pub paths: Vec<PathBuf>,
}

impl DuplicateGroup {
    /// Extra bytes occupied beyond a single copy (`size * (copies - 1)`).
    pub fn extra_bytes(&self) -> u64 {
        self.size
            .saturating_mul(self.paths.len().saturating_sub(1) as u64)
    }
}

/// Completed (or cancelled) result of an on-demand duplicate large file scan.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DuplicateScanResult {
    pub groups: Vec<DuplicateGroup>,
    pub scanned_files: u64,
    pub compared_files: u64,
    pub unreadable_dirs: u64,
    pub unreadable_files: u64,
    pub cloud_files_skipped: u64,
    pub cancelled: bool,
}

impl DuplicateScanResult {
    /// Total extra bytes across all duplicate groups.
    pub fn total_extra_bytes(&self) -> u64 {
        self.groups
            .iter()
            .fold(0u64, |acc, g| acc.saturating_add(g.extra_bytes()))
    }
}

/// Per-worker collector for Stage 1 so walking files at or below `min_bytes`
/// performs zero per-file heap allocations and zero per-file syscalls.
struct SizeBucketCollector {
    min_bytes: u64,
    by_size: HashMap<u64, Vec<PathBuf>>,
    scanned_files: u64,
    unreadable_dirs: u64,
    cloud_files_skipped: u64,
}

impl SizeBucketCollector {
    fn new(min_bytes: u64) -> Self {
        Self {
            min_bytes,
            by_size: HashMap::new(),
            scanned_files: 0,
            unreadable_dirs: 0,
            cloud_files_skipped: 0,
        }
    }

    fn merge(&mut self, other: Self) {
        self.scanned_files = self.scanned_files.saturating_add(other.scanned_files);
        self.unreadable_dirs = self.unreadable_dirs.saturating_add(other.unreadable_dirs);
        self.cloud_files_skipped = self
            .cloud_files_skipped
            .saturating_add(other.cloud_files_skipped);
        if self.by_size.is_empty() {
            self.by_size = other.by_size;
        } else {
            for (size, mut paths) in other.by_size {
                self.by_size.entry(size).or_default().append(&mut paths);
            }
        }
    }
}

struct WorkerCollectors {
    min_bytes: u64,
    slots: Vec<Mutex<Option<SizeBucketCollector>>>,
    fallback: Mutex<Option<SizeBucketCollector>>,
}

impl WorkerCollectors {
    fn new(min_bytes: u64) -> Self {
        let slots = (0..rayon::current_num_threads())
            .map(|_| Mutex::new(None))
            .collect();
        Self {
            min_bytes,
            slots,
            fallback: Mutex::new(None),
        }
    }

    fn with_local<R>(&self, f: impl FnOnce(&mut SizeBucketCollector) -> R) -> R {
        let slot = rayon::current_thread_index()
            .and_then(|idx| self.slots.get(idx))
            .unwrap_or(&self.fallback);
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        let collector = guard.get_or_insert_with(|| SizeBucketCollector::new(self.min_bytes));
        f(collector)
    }

    fn into_merged(self) -> SizeBucketCollector {
        let mut iter = self
            .slots
            .into_iter()
            .chain(std::iter::once(self.fallback))
            .filter_map(|slot| slot.into_inner().unwrap_or_else(|e| e.into_inner()));
        let Some(mut acc) = iter.next() else {
            return SizeBucketCollector::new(self.min_bytes);
        };
        for collector in iter {
            acc.merge(collector);
        }
        acc
    }
}

fn walk_candidates_dir(
    dir: &Path,
    collectors: &WorkerCollectors,
    cancel: &AtomicBool,
    progress: &DuplicateProgress,
) {
    if cancel.load(Relaxed) {
        return;
    }
    let mut subdirs: Vec<PathBuf> = Vec::new();
    let mut dir_files = 0u64;

    collectors.with_local(|collector| {
        let res = walk::list_dir(dir, &mut |e| {
            if e.is_link {
                return;
            }
            if e.is_dir {
                subdirs.push(e.join_to(dir));
                return;
            }
            if e.cloud {
                collector.cloud_files_skipped = collector.cloud_files_skipped.saturating_add(1);
                return;
            }
            dir_files = dir_files.saturating_add(1);
            collector.scanned_files = collector.scanned_files.saturating_add(1);
            if e.size > collector.min_bytes {
                collector
                    .by_size
                    .entry(e.size)
                    .or_default()
                    .push(e.join_to(dir));
            }
        });
        if res.is_err() {
            collector.unreadable_dirs = collector.unreadable_dirs.saturating_add(1);
        }
    });

    if dir_files > 0 {
        progress.scanned_files.fetch_add(dir_files, Relaxed);
    }

    if cancel.load(Relaxed) || subdirs.is_empty() {
        return;
    }
    if subdirs.len() == 1 {
        let sub = subdirs.pop().unwrap();
        drop(subdirs);
        walk_candidates_dir(&sub, collectors, cancel, progress);
        return;
    }
    subdirs
        .into_par_iter()
        .for_each(|sub| walk_candidates_dir(&sub, collectors, cancel, progress));
}

/// Scans `root` for identical files strictly over `min_bytes`.
pub fn scan_duplicates(
    root: &Path,
    min_bytes: u64,
    cancel: &AtomicBool,
    progress: &DuplicateProgress,
) -> std::io::Result<DuplicateScanResult> {
    progress.set_stage(DuplicateStage::Walking);
    if cancel.load(Relaxed) {
        return Ok(DuplicateScanResult {
            cancelled: true,
            ..Default::default()
        });
    }

    let collectors = WorkerCollectors::new(min_bytes);
    let mut subdirs: Vec<PathBuf> = Vec::new();
    let mut root_files = 0u64;
    let root_res = collectors.with_local(|collector| {
        walk::list_dir(root, &mut |e| {
            if e.is_link {
                return;
            }
            if e.is_dir {
                subdirs.push(e.join_to(root));
                return;
            }
            if e.cloud {
                collector.cloud_files_skipped = collector.cloud_files_skipped.saturating_add(1);
                return;
            }
            root_files = root_files.saturating_add(1);
            collector.scanned_files = collector.scanned_files.saturating_add(1);
            if e.size > collector.min_bytes {
                collector
                    .by_size
                    .entry(e.size)
                    .or_default()
                    .push(e.join_to(root));
            }
        })
    });
    if let Err(err) = root_res {
        if cancel.load(Relaxed) {
            return Ok(DuplicateScanResult {
                cancelled: true,
                ..Default::default()
            });
        }
        return Err(err);
    }
    if root_files > 0 {
        progress.scanned_files.fetch_add(root_files, Relaxed);
    }

    if !cancel.load(Relaxed) && !subdirs.is_empty() {
        if subdirs.len() == 1 {
            let sub = subdirs.pop().unwrap();
            drop(subdirs);
            walk_candidates_dir(&sub, &collectors, cancel, progress);
        } else {
            subdirs
                .into_par_iter()
                .for_each(|sub| walk_candidates_dir(&sub, &collectors, cancel, progress));
        }
    }

    let merged = collectors.into_merged();
    let mut result = DuplicateScanResult {
        scanned_files: merged.scanned_files,
        unreadable_dirs: merged.unreadable_dirs,
        cloud_files_skipped: merged.cloud_files_skipped,
        ..Default::default()
    };

    if cancel.load(Relaxed) {
        result.cancelled = true;
        return Ok(result);
    }

    // Stage 1 filter: discard single-file size buckets, sort largest size first
    // so the heaviest duplicate groups are verified first.
    let mut size_buckets: Vec<(u64, Vec<PathBuf>)> = merged
        .by_size
        .into_iter()
        .filter(|(_, paths)| paths.len() >= 2)
        .collect();
    size_buckets.sort_by_key(|a| std::cmp::Reverse(a.0));

    if size_buckets.is_empty() {
        return Ok(result);
    }

    // Stage 2: hard-link deduplication and re-checking cloud/link status.
    progress.set_stage(DuplicateStage::CheckingLinks);
    let mut deduped_buckets: Vec<(u64, Vec<PathBuf>)> = Vec::new();
    for (size, mut paths) in size_buckets {
        if cancel.load(Relaxed) {
            result.cancelled = true;
            return Ok(result);
        }
        paths.sort();
        let kept = deduplicate_by_identity(
            paths,
            cancel,
            &mut result.unreadable_files,
            &mut result.cloud_files_skipped,
            platform::query_file_allocation,
        );
        if cancel.load(Relaxed) {
            result.cancelled = true;
            return Ok(result);
        }
        if kept.len() >= 2 {
            deduped_buckets.push((size, kept));
        }
    }

    if deduped_buckets.is_empty() {
        return Ok(result);
    }

    // Stages 3 & 4: partial head+tail fingerprint, then full byte-for-byte comparison
    // using large reusable buffers.
    progress.set_stage(DuplicateStage::Comparing);
    let mut sample_buf = vec![0u8; PARTIAL_SAMPLE_BYTES];
    let mut buf_a = vec![0u8; COMPARE_BUF_BYTES];
    let mut buf_b = vec![0u8; COMPARE_BUF_BYTES];

    for (size, paths) in deduped_buckets {
        if cancel.load(Relaxed) {
            result.cancelled = true;
            return Ok(result);
        }

        // Stage 3: head + tail 64 KiB fingerprint pre-filter.
        let mut by_partial: HashMap<u64, Vec<PathBuf>> = HashMap::new();
        for path in paths {
            if cancel.load(Relaxed) {
                result.cancelled = true;
                return Ok(result);
            }
            pace::obey();
            match partial_fingerprint(&path, size, &mut sample_buf, cancel) {
                PartialOutcome::Hash(h) => {
                    by_partial.entry(h).or_default().push(path);
                }
                #[cfg(any(windows, test))]
                PartialOutcome::CloudOnly => {
                    result.cloud_files_skipped = result.cloud_files_skipped.saturating_add(1);
                }
                PartialOutcome::SkipLink => {}
                PartialOutcome::Unreadable => {
                    result.unreadable_files = result.unreadable_files.saturating_add(1);
                }
                PartialOutcome::Cancelled => {
                    result.cancelled = true;
                    return Ok(result);
                }
            }
        }

        // Stage 4: full byte-for-byte comparison within each multi-file partial bucket.
        for candidates in by_partial.into_values() {
            if candidates.len() < 2 {
                continue;
            }
            let groups = partition_identical_files(
                candidates,
                size,
                &mut buf_a,
                &mut buf_b,
                cancel,
                progress,
                &mut result,
            );
            if cancel.load(Relaxed) {
                result.cancelled = true;
                return Ok(result);
            }
            result.groups.extend(groups);
        }
    }

    // Sort groups by extra space descending, then per-file size descending, then first path.
    result.groups.sort_by(|a, b| {
        b.extra_bytes()
            .cmp(&a.extra_bytes())
            .then_with(|| b.size.cmp(&a.size))
            .then_with(|| a.paths.first().cmp(&b.paths.first()))
    });

    Ok(result)
}

/// Deduplicates `paths` by `(volume_id, file_id)` using `query_alloc`.
/// Hard links (`nlink > 1`) to the same underlying file keep only the first path;
/// single-link files (`nlink <= 1`) bypass `seen_ids` so drives that report file
/// index `0` for every file do not collapse distinct files into one.
/// Files whose identity is unavailable (`link: None`) are excluded and counted in
/// `unreadable_files` so Mopper never claims extra space for an unverified pair.
fn deduplicate_by_identity(
    paths: Vec<PathBuf>,
    cancel: &AtomicBool,
    unreadable_files: &mut u64,
    cloud_files_skipped: &mut u64,
    mut query_alloc: impl FnMut(&Path) -> FileAllocation,
) -> Vec<PathBuf> {
    #[cfg(not(any(windows, test)))]
    let _ = cloud_files_skipped;
    let mut seen_ids: HashMap<(u64, u64), ()> = HashMap::new();
    let mut kept = Vec::new();
    for path in paths {
        if cancel.load(Relaxed) {
            break;
        }
        pace::obey();
        match query_alloc(&path) {
            FileAllocation::Measured {
                link: Some((vol, id, nlink)),
                ..
            } => {
                if nlink <= 1 || seen_ids.insert((vol, id), ()).is_none() {
                    kept.push(path);
                }
            }
            FileAllocation::Measured { link: None, .. } => {
                *unreadable_files = unreadable_files.saturating_add(1);
            }
            #[cfg(any(windows, test))]
            FileAllocation::CloudOnly => {
                *cloud_files_skipped = cloud_files_skipped.saturating_add(1);
            }
            FileAllocation::SkipLink => {}
            FileAllocation::Unreadable => {
                *unreadable_files = unreadable_files.saturating_add(1);
            }
        }
    }
    kept
}

enum PartialOutcome {
    Hash(u64),
    #[cfg(any(windows, test))]
    CloudOnly,
    SkipLink,
    Unreadable,
    Cancelled,
}

enum SafeOpen {
    Opened(File),
    #[cfg(any(windows, test))]
    CloudOnly,
    SkipLink,
    Unreadable,
}

/// Re-checks `platform::query_file_allocation` immediately before opening `path`
/// so a file that became cloud-only or a link after directory listing is never
/// hydrated or followed. Also confirms the opened handle still matches
/// `expected_size`.
fn safe_open_verified(path: &Path, expected_size: u64) -> SafeOpen {
    match platform::query_file_allocation(path) {
        FileAllocation::Measured { link: Some(_), .. } => {}
        FileAllocation::Measured { link: None, .. } | FileAllocation::Unreadable => {
            return SafeOpen::Unreadable;
        }
        #[cfg(any(windows, test))]
        FileAllocation::CloudOnly => return SafeOpen::CloudOnly,
        FileAllocation::SkipLink => return SafeOpen::SkipLink,
    }
    let Ok(file) = File::open(path) else {
        return SafeOpen::Unreadable;
    };
    let Ok(meta) = file.metadata() else {
        return SafeOpen::Unreadable;
    };
    if !meta.is_file() || meta.len() != expected_size {
        return SafeOpen::Unreadable;
    }
    SafeOpen::Opened(file)
}

/// Reads exactly `buf.len()` bytes from `file`, retrying on `Interrupted`.
fn read_exact_checked(file: &mut File, buf: &mut [u8]) -> std::io::Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "file shrank while reading",
                ));
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Deterministic 64-bit FNV-1a mixer used strictly as a Stage 3 pre-filter key.
/// Equality is never decided from this hash.
fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    const PRIME: u64 = 0x0000_0100_0000_01B3;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn partial_fingerprint(
    path: &Path,
    expected_size: u64,
    buf: &mut [u8],
    cancel: &AtomicBool,
) -> PartialOutcome {
    if cancel.load(Relaxed) {
        return PartialOutcome::Cancelled;
    }
    let mut file = match safe_open_verified(path, expected_size) {
        SafeOpen::Opened(f) => f,
        #[cfg(any(windows, test))]
        SafeOpen::CloudOnly => return PartialOutcome::CloudOnly,
        SafeOpen::SkipLink => return PartialOutcome::SkipLink,
        SafeOpen::Unreadable => return PartialOutcome::Unreadable,
    };

    let head_len = (expected_size.min(buf.len() as u64)) as usize;
    if read_exact_checked(&mut file, &mut buf[..head_len]).is_err() {
        return PartialOutcome::Unreadable;
    }
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    hash = fnv1a_update(hash, &expected_size.to_le_bytes());
    hash = fnv1a_update(hash, &buf[..head_len]);

    if cancel.load(Relaxed) {
        return PartialOutcome::Cancelled;
    }

    if expected_size > head_len as u64 {
        let tail_len = (expected_size.min(buf.len() as u64)) as usize;
        let tail_offset = expected_size - tail_len as u64;
        if file.seek(SeekFrom::Start(tail_offset)).is_err() {
            return PartialOutcome::Unreadable;
        }
        pace::obey();
        if read_exact_checked(&mut file, &mut buf[..tail_len]).is_err() {
            return PartialOutcome::Unreadable;
        }
        hash = fnv1a_update(hash, &buf[..tail_len]);
    }

    // Confirm file did not grow or shrink while sampling.
    if file.metadata().ok().map(|m| m.len()) != Some(expected_size) {
        return PartialOutcome::Unreadable;
    }

    PartialOutcome::Hash(hash)
}

enum CompareOutcome {
    Equal,
    Different,
    LeftFailed(FileFail),
    RightFailed(FileFail),
    Cancelled,
}

enum FileFail {
    #[cfg(any(windows, test))]
    CloudOnly,
    SkipLink,
    Unreadable,
}

/// Compares `left` and `right` byte for byte across their full `expected_size`
/// using reusable chunk buffers, obeying pacing and cancellation between chunks.
fn compare_files_full(
    left: &Path,
    right: &Path,
    expected_size: u64,
    buf_a: &mut [u8],
    buf_b: &mut [u8],
    cancel: &AtomicBool,
) -> CompareOutcome {
    if cancel.load(Relaxed) {
        return CompareOutcome::Cancelled;
    }
    let mut file_a = match safe_open_verified(left, expected_size) {
        SafeOpen::Opened(f) => f,
        #[cfg(any(windows, test))]
        SafeOpen::CloudOnly => return CompareOutcome::LeftFailed(FileFail::CloudOnly),
        SafeOpen::SkipLink => return CompareOutcome::LeftFailed(FileFail::SkipLink),
        SafeOpen::Unreadable => return CompareOutcome::LeftFailed(FileFail::Unreadable),
    };
    let mut file_b = match safe_open_verified(right, expected_size) {
        SafeOpen::Opened(f) => f,
        #[cfg(any(windows, test))]
        SafeOpen::CloudOnly => return CompareOutcome::RightFailed(FileFail::CloudOnly),
        SafeOpen::SkipLink => return CompareOutcome::RightFailed(FileFail::SkipLink),
        SafeOpen::Unreadable => return CompareOutcome::RightFailed(FileFail::Unreadable),
    };

    let chunk_cap = buf_a.len().min(buf_b.len());
    let mut remaining = expected_size;
    while remaining > 0 {
        if cancel.load(Relaxed) {
            return CompareOutcome::Cancelled;
        }
        pace::obey();
        let to_read = remaining.min(chunk_cap as u64) as usize;
        if read_exact_checked(&mut file_a, &mut buf_a[..to_read]).is_err() {
            return CompareOutcome::LeftFailed(FileFail::Unreadable);
        }
        if read_exact_checked(&mut file_b, &mut buf_b[..to_read]).is_err() {
            return CompareOutcome::RightFailed(FileFail::Unreadable);
        }
        if buf_a[..to_read] != buf_b[..to_read] {
            return CompareOutcome::Different;
        }
        remaining -= to_read as u64;
    }

    // Confirm neither file grew past `expected_size` while reading.
    let mut extra = [0u8; 1];
    match file_a.read(&mut extra) {
        Ok(0) => {}
        _ => return CompareOutcome::LeftFailed(FileFail::Unreadable),
    }
    match file_b.read(&mut extra) {
        Ok(0) => {}
        _ => return CompareOutcome::RightFailed(FileFail::Unreadable),
    }

    CompareOutcome::Equal
}

fn record_file_fail(fail: FileFail, unreadable_files: &mut u64, cloud_files_skipped: &mut u64) {
    match fail {
        #[cfg(any(windows, test))]
        FileFail::CloudOnly => {
            *cloud_files_skipped = cloud_files_skipped.saturating_add(1);
        }
        #[cfg(not(any(windows, test)))]
        _ if false => {
            let _ = cloud_files_skipped;
        }
        FileFail::SkipLink => {}
        FileFail::Unreadable => {
            *unreadable_files = unreadable_files.saturating_add(1);
        }
    }
}

fn partition_identical_files(
    candidates: Vec<PathBuf>,
    expected_size: u64,
    buf_a: &mut [u8],
    buf_b: &mut [u8],
    cancel: &AtomicBool,
    progress: &DuplicateProgress,
    result: &mut DuplicateScanResult,
) -> Vec<DuplicateGroup> {
    let mut classes: Vec<Vec<PathBuf>> = Vec::new();

    for cand in candidates {
        if cancel.load(Relaxed) {
            return Vec::new();
        }
        result.compared_files = result.compared_files.saturating_add(1);
        progress.compared_files.fetch_add(1, Relaxed);

        if classes.is_empty() {
            classes.push(vec![cand]);
            continue;
        }

        let mut matched = false;
        let mut cand_failed = false;
        let mut idx = 0;
        while idx < classes.len() {
            if cancel.load(Relaxed) {
                return Vec::new();
            }
            let rep = &classes[idx][0];
            match compare_files_full(rep, &cand, expected_size, buf_a, buf_b, cancel) {
                CompareOutcome::Equal => {
                    classes[idx].push(cand.clone());
                    matched = true;
                    break;
                }
                CompareOutcome::Different => {
                    idx += 1;
                }
                CompareOutcome::LeftFailed(fail) => {
                    record_file_fail(
                        fail,
                        &mut result.unreadable_files,
                        &mut result.cloud_files_skipped,
                    );
                    classes[idx].remove(0);
                    if classes[idx].is_empty() {
                        classes.remove(idx);
                    }
                    // Retry comparing `cand` against the next representative at `idx`.
                }
                CompareOutcome::RightFailed(fail) => {
                    record_file_fail(
                        fail,
                        &mut result.unreadable_files,
                        &mut result.cloud_files_skipped,
                    );
                    cand_failed = true;
                    break;
                }
                CompareOutcome::Cancelled => {
                    return Vec::new();
                }
            }
        }
        if !matched && !cand_failed {
            classes.push(vec![cand]);
        }
    }

    classes
        .into_iter()
        .filter(|paths| paths.len() >= 2)
        .map(|mut paths| {
            paths.sort();
            DuplicateGroup {
                size: expected_size,
                paths,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    mod duplicate_scanner_tests {
        use super::super::*;
        use std::fs;
        use std::sync::atomic::AtomicU64;

        fn temp_dir(label: &str) -> PathBuf {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let n = NEXT.fetch_add(1, Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("mopper-dupes-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            dir
        }

        #[test]
        fn finds_exact_duplicates_over_threshold_sorted_by_extra_space() {
            let dir = temp_dir("exact");
            let sub = dir.join("sub");
            fs::create_dir_all(&sub).unwrap();

            // Group A: 3 copies of 200 B -> 400 B extra
            let data_a = vec![b'A'; 200];
            fs::write(dir.join("a1.bin"), &data_a).unwrap();
            fs::write(sub.join("a2.bin"), &data_a).unwrap();
            fs::write(sub.join("a3.bin"), &data_a).unwrap();

            // Group B: 2 copies of 500 B -> 500 B extra (should sort before Group A)
            let data_b = vec![b'B'; 500];
            fs::write(dir.join("b1.bin"), &data_b).unwrap();
            fs::write(sub.join("b2.bin"), &data_b).unwrap();

            // Unique file: should not appear
            fs::write(dir.join("unique.bin"), vec![b'U'; 300]).unwrap();

            let cancel = AtomicBool::new(false);
            let progress = DuplicateProgress::default();
            let res = scan_duplicates(&dir, 100, &cancel, &progress).unwrap();

            assert!(!res.cancelled);
            assert_eq!(res.groups.len(), 2);
            assert_eq!(res.groups[0].size, 500);
            assert_eq!(res.groups[0].paths.len(), 2);
            assert_eq!(res.groups[0].extra_bytes(), 500);
            assert_eq!(res.groups[1].size, 200);
            assert_eq!(res.groups[1].paths.len(), 3);
            assert_eq!(res.groups[1].extra_bytes(), 400);
            assert_eq!(res.total_extra_bytes(), 900);
            assert_eq!(res.unreadable_files, 0);
            assert_eq!(res.unreadable_dirs, 0);

            let _ = fs::remove_dir_all(&dir);
        }

        #[test]
        fn excludes_files_at_exact_threshold_including_50_mib_boundary() {
            let dir = temp_dir("exact-threshold");
            // Strictly over min_bytes: files equal to min_bytes must be excluded.
            let min_bytes = 256;
            let at_threshold = vec![b'X'; min_bytes as usize];
            fs::write(dir.join("eq1.bin"), &at_threshold).unwrap();
            fs::write(dir.join("eq2.bin"), &at_threshold).unwrap();

            let over_threshold = vec![b'Y'; (min_bytes + 1) as usize];
            fs::write(dir.join("gt1.bin"), &over_threshold).unwrap();
            fs::write(dir.join("gt2.bin"), &over_threshold).unwrap();

            let cancel = AtomicBool::new(false);
            let progress = DuplicateProgress::default();
            let res = scan_duplicates(&dir, min_bytes, &cancel, &progress).unwrap();

            assert_eq!(res.groups.len(), 1);
            assert_eq!(res.groups[0].size, min_bytes + 1);
            assert_eq!(DUPLICATE_MIN_BYTES, 50 * 1024 * 1024);

            let _ = fs::remove_dir_all(&dir);
        }

        #[test]
        fn rejects_same_size_identical_head_and_tail_with_one_middle_byte_different() {
            let dir = temp_dir("middle-diff");
            // Larger than 2 * PARTIAL_SAMPLE_BYTES (128 KiB) so the differing
            // byte sits strictly outside both the 64 KiB head and 64 KiB tail.
            let len = PARTIAL_SAMPLE_BYTES * 2 + 4096;
            let mut file_a = vec![0x5Au8; len];
            let mut file_b = vec![0x5Au8; len];
            file_b[PARTIAL_SAMPLE_BYTES + 1024] ^= 0x01;

            // Also include an exact copy of file_a to prove exact match still works
            // alongside a same-partial-hash non-match.
            fs::write(dir.join("a1.bin"), &file_a).unwrap();
            fs::write(dir.join("a2.bin"), &file_a).unwrap();
            fs::write(dir.join("b_diff_mid.bin"), &file_b).unwrap();

            // Mutate file_a slightly in the middle for a second pair check? No,
            // just confirm b_diff_mid.bin is NOT grouped with a1/a2.
            let _ = &mut file_a;

            let cancel = AtomicBool::new(false);
            let progress = DuplicateProgress::default();
            let res = scan_duplicates(&dir, 1024, &cancel, &progress).unwrap();

            assert!(!res.cancelled);
            assert_eq!(res.groups.len(), 1);
            assert_eq!(res.groups[0].paths.len(), 2);
            assert!(res.groups[0]
                .paths
                .iter()
                .all(|p| !p.ends_with("b_diff_mid.bin")));

            let _ = fs::remove_dir_all(&dir);
        }

        #[test]
        fn hard_links_to_one_file_are_not_reported_as_duplicates() {
            let dir = temp_dir("hardlinks");
            let original = dir.join("orig.bin");
            let linked = dir.join("link.bin");
            fs::write(&original, vec![b'H'; 4096]).unwrap();
            fs::hard_link(&original, &linked).unwrap();

            let cancel = AtomicBool::new(false);
            let progress = DuplicateProgress::default();
            let res = scan_duplicates(&dir, 1024, &cancel, &progress).unwrap();

            assert!(!res.cancelled);
            assert!(
                res.groups.is_empty(),
                "hard links to one file must not be reported as duplicates: {:?}",
                res.groups
            );

            // Adding a genuine separate copy should report only 2 copies (not 3).
            let copy = dir.join("copy.bin");
            fs::write(&copy, vec![b'H'; 4096]).unwrap();
            let res2 = scan_duplicates(&dir, 1024, &cancel, &progress).unwrap();
            assert_eq!(res2.groups.len(), 1);
            assert_eq!(res2.groups[0].paths.len(), 2);

            let _ = fs::remove_dir_all(&dir);
        }

        #[test]
        fn unavailable_file_identity_and_cloud_only_are_never_counted_as_duplicates() {
            let cancel = AtomicBool::new(false);
            let mut unreadable = 0;
            let mut cloud = 0;
            let paths = vec![
                PathBuf::from("/a"),
                PathBuf::from("/b"),
                PathBuf::from("/cloud"),
            ];
            let kept = deduplicate_by_identity(paths, &cancel, &mut unreadable, &mut cloud, |p| {
                if p == Path::new("/cloud") {
                    FileAllocation::CloudOnly
                } else {
                    FileAllocation::Measured {
                        allocated: 4096,
                        link: None,
                    }
                }
            });
            assert!(kept.is_empty());
            assert_eq!(unreadable, 2);
            assert_eq!(cloud, 1);
        }

        #[test]
        fn zero_file_id_single_link_files_are_all_kept() {
            let cancel = AtomicBool::new(false);
            let mut unreadable = 0;
            let mut cloud = 0;
            let paths = vec![
                PathBuf::from("/net/a.bin"),
                PathBuf::from("/net/b.bin"),
                PathBuf::from("/net/c.bin"),
            ];
            let kept = deduplicate_by_identity(
                paths.clone(),
                &cancel,
                &mut unreadable,
                &mut cloud,
                |_| FileAllocation::Measured {
                    allocated: 4096,
                    link: Some((7, 0, 1)),
                },
            );
            assert_eq!(kept, paths);
            assert_eq!(unreadable, 0);
            assert_eq!(cloud, 0);
        }

        #[test]
        fn hard_links_with_nlink_above_one_keep_first_path() {
            let cancel = AtomicBool::new(false);
            let mut unreadable = 0;
            let mut cloud = 0;
            let paths = vec![
                PathBuf::from("/vol/link1.bin"),
                PathBuf::from("/vol/link2.bin"),
                PathBuf::from("/vol/link3.bin"),
            ];
            let kept = deduplicate_by_identity(paths, &cancel, &mut unreadable, &mut cloud, |_| {
                FileAllocation::Measured {
                    allocated: 4096,
                    link: Some((1, 42, 3)),
                }
            });
            assert_eq!(kept, vec![PathBuf::from("/vol/link1.bin")]);
            assert_eq!(unreadable, 0);
            assert_eq!(cloud, 0);
        }

        #[test]
        fn mixed_zero_id_single_links_and_hard_links_deduplicate_only_hard_links() {
            let cancel = AtomicBool::new(false);
            let mut unreadable = 0;
            let mut cloud = 0;
            let paths = vec![
                PathBuf::from("/mix/net1.bin"),
                PathBuf::from("/mix/hl_a1.bin"),
                PathBuf::from("/mix/net2.bin"),
                PathBuf::from("/mix/hl_a2.bin"),
                PathBuf::from("/mix/hl_b1.bin"),
                PathBuf::from("/mix/no_id.bin"),
                PathBuf::from("/mix/hl_b2.bin"),
                PathBuf::from("/mix/net3.bin"),
            ];
            let kept = deduplicate_by_identity(paths, &cancel, &mut unreadable, &mut cloud, |p| {
                let link = match p.file_name().and_then(|n| n.to_str()) {
                    Some("net1.bin" | "net2.bin" | "net3.bin") => Some((9, 0, 1)),
                    Some("hl_a1.bin" | "hl_a2.bin") => Some((9, 100, 2)),
                    Some("hl_b1.bin" | "hl_b2.bin") => Some((9, 200, 2)),
                    Some("no_id.bin") => None,
                    other => panic!("unexpected path: {other:?}"),
                };
                FileAllocation::Measured {
                    allocated: 4096,
                    link,
                }
            });
            assert_eq!(
                kept,
                vec![
                    PathBuf::from("/mix/net1.bin"),
                    PathBuf::from("/mix/hl_a1.bin"),
                    PathBuf::from("/mix/net2.bin"),
                    PathBuf::from("/mix/hl_b1.bin"),
                    PathBuf::from("/mix/net3.bin"),
                ]
            );
            assert_eq!(unreadable, 1);
            assert_eq!(cloud, 0);
        }

        #[cfg(unix)]
        #[test]
        fn symlinks_are_skipped_without_following() {
            use std::os::unix::fs::symlink;

            let dir = temp_dir("symlinks");
            let real_file = dir.join("real.bin");
            fs::write(&real_file, vec![b'S'; 4096]).unwrap();
            symlink(&real_file, dir.join("file_link.bin")).unwrap();

            let target_dir = temp_dir("symlinks-target");
            fs::write(target_dir.join("outside.bin"), vec![b'S'; 4096]).unwrap();
            symlink(&target_dir, dir.join("dir_link")).unwrap();

            let cancel = AtomicBool::new(false);
            let progress = DuplicateProgress::default();
            let res = scan_duplicates(&dir, 1024, &cancel, &progress).unwrap();

            assert!(!res.cancelled);
            assert!(
                res.groups.is_empty(),
                "symlinks must be skipped without following: {:?}",
                res.groups
            );

            let _ = fs::remove_dir_all(&dir);
            let _ = fs::remove_dir_all(&target_dir);
        }

        #[cfg(unix)]
        #[test]
        fn unreadable_files_are_excluded_and_counted() {
            use std::os::unix::fs::PermissionsExt;

            let dir = temp_dir("unreadable");
            let good = dir.join("good.bin");
            let bad = dir.join("bad.bin");
            fs::write(&good, vec![b'R'; 4096]).unwrap();
            fs::write(&bad, vec![b'R'; 4096]).unwrap();

            // Make `bad.bin` unreadable (mode 0o000). Skip assertion if running as root
            // where DAC_OVERRIDE still allows reading mode 0o000 files.
            fs::set_permissions(&bad, fs::Permissions::from_mode(0o000)).unwrap();
            let actually_unreadable = File::open(&bad).is_err();

            let cancel = AtomicBool::new(false);
            let progress = DuplicateProgress::default();
            let res = scan_duplicates(&dir, 1024, &cancel, &progress).unwrap();

            // Restore permissions before cleanup.
            let _ = fs::set_permissions(&bad, fs::Permissions::from_mode(0o644));
            let _ = fs::remove_dir_all(&dir);

            if actually_unreadable {
                assert!(res.groups.is_empty());
                assert_eq!(res.unreadable_files, 1);
            }
        }

        #[test]
        fn cooperative_cancellation_stops_and_marks_cancelled() {
            let dir = temp_dir("cancel");
            fs::write(dir.join("a.bin"), vec![b'C'; 4096]).unwrap();
            fs::write(dir.join("b.bin"), vec![b'C'; 4096]).unwrap();

            let cancel = AtomicBool::new(true);
            let progress = DuplicateProgress::default();
            let res = scan_duplicates(&dir, 1024, &cancel, &progress).unwrap();

            assert!(res.cancelled);
            assert!(res.groups.is_empty());

            let _ = fs::remove_dir_all(&dir);
        }
    }
}
