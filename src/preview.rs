//! On-demand, read-only, bounded scoped file preview for findings and leftovers.
//!
//! Runs only when the user clicks *Preview files* — never on the initial scan
//! hot path. Named-file rules (`Scope::only_files`) read directly from
//! `Finding::seen` with zero disk I/O; whole-folder and age-filtered findings
//! walk on a cancellable background thread using the exact same `rules::covers`,
//! `Scope`, `measured_at`, `exclude`, `personal`, no-link, and no-cloud rules
//! that `clean.rs` enforces.

use crate::model::Finding;
use crate::platform::{is_reparse, is_within_norm, norm};
use crate::rules;
use crate::walk::list_dir;
use rayon::prelude::*;
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;

/// Maximum number of largest matched items retained in memory for inline preview.
pub const PREVIEW_LIMIT: usize = 200;

/// Maximum directory recursion depth (matches `clean.rs`).
const MAX_DEPTH: u32 = 64;

/// One matched file shown in the inline preview list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewItem {
    /// Path relative to the finding's root folder (prefixed with the root
    /// folder's name when a finding spans multiple root folders).
    pub rel_path: String,
    pub bytes: u64,
    /// Last-modified Unix timestamp in seconds (0 when read from `Finding::seen`
    /// without touching disk).
    pub mtime: u64,
}

/// Wrapper that orders `PreviewItem` as a min-heap by `(bytes, Reverse(rel_path))`
/// so a bounded `BinaryHeap` retains the `PREVIEW_LIMIT` largest items (breaking
/// ties deterministically in favor of lexicographically earlier paths).
#[derive(Clone, Debug, PartialEq, Eq)]
struct MinHeapItem(PreviewItem);

impl Ord for MinHeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse bytes so the smallest byte size is at the top of the max-heap
        // (turning BinaryHeap into a min-heap for bytes). For equal bytes,
        // keep lexicographically smaller rel_path (so larger rel_path sits at
        // the top and gets evicted first).
        other
            .0
            .bytes
            .cmp(&self.0.bytes)
            .then_with(|| self.0.rel_path.cmp(&other.0.rel_path))
    }
}

impl PartialOrd for MinHeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

struct TopPreview {
    limit: usize,
    heap: BinaryHeap<MinHeapItem>,
}

impl TopPreview {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            heap: BinaryHeap::with_capacity(limit.saturating_add(1)),
        }
    }

    fn may_qualify(&self, bytes: u64) -> bool {
        if self.limit == 0 {
            return false;
        }
        self.heap.len() < self.limit
            || self
                .heap
                .peek()
                .is_some_and(|smallest| bytes >= smallest.0.bytes)
    }

    fn push(&mut self, item: PreviewItem) {
        if self.limit == 0 {
            return;
        }
        let candidate = MinHeapItem(item);
        if self.heap.len() < self.limit {
            self.heap.push(candidate);
        } else if let Some(smallest) = self.heap.peek() {
            // In our ordering, `candidate < smallest` means candidate is strictly
            // better (larger bytes, or equal bytes with earlier rel_path).
            if candidate < *smallest {
                self.heap.pop();
                self.heap.push(candidate);
            }
        }
    }

    fn merge(&mut self, other: Self) {
        if self.heap.is_empty() && self.limit == other.limit {
            self.heap = other.heap;
        } else {
            for MinHeapItem(item) in other.heap {
                self.push(item);
            }
        }
    }

    fn into_sorted_vec(self) -> Vec<PreviewItem> {
        let mut out: Vec<PreviewItem> = self.heap.into_iter().map(|m| m.0).collect();
        out.sort_by(|a, b| {
            b.bytes
                .cmp(&a.bytes)
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });
        out
    }
}

/// Result of previewing a finding's matched files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreviewResult {
    /// Up to [`PREVIEW_LIMIT`] largest matched files, sorted largest first.
    pub items: Vec<PreviewItem>,
    /// Total number of matched files (may exceed `items.len()`).
    pub total_matched: u64,
    /// Total bytes across all matched files.
    pub total_bytes: u64,
    /// Files skipped because they are newer than `Scope::min_age_days`.
    pub excluded_by_age: u64,
    /// Files skipped because they were created or modified at or after `measured_at`.
    pub excluded_changed: u64,
    /// Kept personal folders or files skipped (decision 13).
    pub excluded_personal: u64,
    /// Separate cache folders or files (`Finding::exclude`) skipped.
    pub excluded_cache: u64,
    /// Symlinks or junctions skipped without following.
    pub skipped_links: u64,
    /// Cloud-only placeholder files skipped.
    pub skipped_cloud: u64,
    /// Root folders that no longer exist on disk.
    pub missing_roots: u64,
    /// Directories that could not be listed.
    pub unreadable_dirs: u64,
    /// True if cancelled before finishing.
    pub cancelled: bool,
    /// True if built directly from `Finding::seen` with zero disk I/O.
    pub from_seen: bool,
}

impl PreviewResult {
    /// True if any files or folders were excluded or skipped.
    pub fn has_exclusions(&self) -> bool {
        self.excluded_by_age > 0
            || self.excluded_changed > 0
            || self.excluded_personal > 0
            || self.excluded_cache > 0
            || self.skipped_links > 0
            || self.skipped_cloud > 0
    }
}

/// Builds a preview immediately from `Finding::seen` with zero disk I/O.
/// Used for named-file rules (`!f.scope.only_files.is_empty()`).
pub fn from_seen(f: &Finding) -> PreviewResult {
    let mut top = TopPreview::new(PREVIEW_LIMIT);
    let mut total_bytes = 0u64;
    for (name, bytes) in &f.seen {
        total_bytes = total_bytes.saturating_add(*bytes);
        top.push(PreviewItem {
            rel_path: name.clone(),
            bytes: *bytes,
            mtime: 0,
        });
    }
    PreviewResult {
        items: top.into_sorted_vec(),
        total_matched: f.seen.len() as u64,
        total_bytes,
        from_seen: true,
        ..Default::default()
    }
}

/// Enumerates matched files for `f` using the same scope, age, `measured_at`,
/// `exclude`, `kept_personal`, no-symlink, and no-cloud rules as `clean.rs`.
///
/// For named-file rules (`!f.scope.only_files.is_empty()`), returns
/// [`from_seen`] immediately with zero disk I/O.
pub fn preview_finding(
    f: &Finding,
    kept_personal: &[PathBuf],
    now_unix: u64,
    cancel: &AtomicBool,
) -> PreviewResult {
    if !f.scope.only_files.is_empty() {
        return from_seen(f);
    }

    let cutoff = if f.scope.min_age_days == 0 {
        0
    } else {
        let anchor = if f.measured_at != 0 {
            f.measured_at.min(now_unix)
        } else {
            now_unix
        };
        f.scope.cutoff_at(anchor).max(1)
    };
    let multi_root = f.paths.len() > 1;
    let kept_personal_norm: Vec<String> = kept_personal.iter().map(|p| norm(p)).collect();
    let exclude_norm: Vec<String> = f.exclude.iter().map(|p| norm(p)).collect();
    let kept_personal_refs: Vec<&str> = kept_personal_norm.iter().map(String::as_str).collect();
    let exclude_refs: Vec<&str> = exclude_norm.iter().map(String::as_str).collect();

    let workers = WorkerPreviews::new(PREVIEW_LIMIT);
    let ctx = WalkContext {
        finding: f,
        cutoff,
        cancel,
        workers: &workers,
    };
    let mut root_res = PreviewResult::default();

    for (idx, root) in f.paths.iter().enumerate() {
        if cancel.load(Relaxed) {
            root_res.cancelled = true;
            return finalize_preview(root_res, workers);
        }
        // Never follow a symlinked/junction root.
        match fs::symlink_metadata(root) {
            Ok(meta) if meta.file_type().is_symlink() || is_reparse(&meta) => {
                root_res.skipped_links += 1;
                continue;
            }
            Ok(meta) if !meta.is_dir() => continue,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                root_res.missing_roots += 1;
                continue;
            }
            Err(_) => {
                root_res.unreadable_dirs += 1;
                continue;
            }
        }
        let prefix = if multi_root {
            root_prefix(root, idx)
        } else {
            String::new()
        };
        walk_dir(root, &prefix, 0, &kept_personal_refs, &exclude_refs, &ctx);
        if cancel.load(Relaxed) {
            root_res.cancelled = true;
            return finalize_preview(root_res, workers);
        }
    }

    finalize_preview(root_res, workers)
}

fn finalize_preview(mut root_res: PreviewResult, workers: WorkerPreviews) -> PreviewResult {
    let mut merged = workers.into_merged();
    merged.res.skipped_links += root_res.skipped_links;
    merged.res.missing_roots += root_res.missing_roots;
    merged.res.unreadable_dirs += root_res.unreadable_dirs;
    merged.res.cancelled |= root_res.cancelled;
    root_res = merged.res;
    if !root_res.cancelled {
        root_res.items = merged.top.into_sorted_vec();
    }
    root_res
}

fn root_prefix(root: &Path, idx: usize) -> String {
    root.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("folder-{}", idx + 1))
}

fn join_rel(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        let mut s = String::with_capacity(prefix.len() + 1 + name.len());
        s.push_str(prefix);
        s.push('/');
        s.push_str(name);
        s
    }
}

struct WorkerPreview {
    top: TopPreview,
    res: PreviewResult,
}

impl WorkerPreview {
    fn new(limit: usize) -> Self {
        Self {
            top: TopPreview::new(limit),
            res: PreviewResult::default(),
        }
    }

    fn merge(&mut self, other: Self) {
        self.top.merge(other.top);
        self.res.total_matched += other.res.total_matched;
        self.res.total_bytes = self.res.total_bytes.saturating_add(other.res.total_bytes);
        self.res.excluded_by_age += other.res.excluded_by_age;
        self.res.excluded_changed += other.res.excluded_changed;
        self.res.excluded_personal += other.res.excluded_personal;
        self.res.excluded_cache += other.res.excluded_cache;
        self.res.skipped_links += other.res.skipped_links;
        self.res.skipped_cloud += other.res.skipped_cloud;
        self.res.missing_roots += other.res.missing_roots;
        self.res.unreadable_dirs += other.res.unreadable_dirs;
        self.res.cancelled |= other.res.cancelled;
    }
}

/// Per-worker `WorkerPreview` pool reused across a full `walk_dir` traversal
/// so collector creation and merging scale with Rayon worker threads rather
/// than branching directories.
struct WorkerPreviews {
    limit: usize,
    slots: Vec<Mutex<Option<WorkerPreview>>>,
    fallback: Mutex<Option<WorkerPreview>>,
}

impl WorkerPreviews {
    fn new(limit: usize) -> Self {
        let slots = (0..rayon::current_num_threads())
            .map(|_| Mutex::new(None))
            .collect();
        Self {
            limit,
            slots,
            fallback: Mutex::new(None),
        }
    }

    /// Runs `f` with the current Rayon worker's collector (lazily initialized),
    /// or `fallback` when called outside a Rayon worker thread.
    /// Callers must not recurse or schedule Rayon work inside `f`.
    fn with_local<R>(&self, f: impl FnOnce(&mut WorkerPreview) -> R) -> R {
        let slot = rayon::current_thread_index()
            .and_then(|idx| self.slots.get(idx))
            .unwrap_or(&self.fallback);
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        let worker = guard.get_or_insert_with(|| WorkerPreview::new(self.limit));
        f(worker)
    }

    fn into_merged(self) -> WorkerPreview {
        let mut iter = self
            .slots
            .into_iter()
            .chain(std::iter::once(self.fallback))
            .filter_map(|slot| slot.into_inner().unwrap_or_else(|e| e.into_inner()));
        let Some(mut acc) = iter.next() else {
            return WorkerPreview::new(self.limit);
        };
        for worker in iter {
            acc.merge(worker);
        }
        acc
    }
}

struct WalkContext<'a> {
    finding: &'a Finding,
    cutoff: u64,
    cancel: &'a AtomicBool,
    workers: &'a WorkerPreviews,
}

enum ActiveExclusions<'a> {
    Borrowed(&'a [&'a str]),
    Owned(Vec<&'a str>),
}

impl<'a> ActiveExclusions<'a> {
    fn as_slice(&self) -> &[&'a str] {
        match self {
            Self::Borrowed(slice) => slice,
            Self::Owned(vec) => vec.as_slice(),
        }
    }
}

/// Filters `exclusions` to those that can match a direct child or descendant
/// of `dir_norm`, retaining exclusions where `is_within_norm(dir_norm, ex)` is
/// true so direct children of an excluded root still increment exclusion counts.
fn prune_exclusions<'a>(exclusions: &'a [&'a str], dir_norm: &str) -> ActiveExclusions<'a> {
    if exclusions.is_empty() {
        return ActiveExclusions::Borrowed(&[]);
    }
    let relevant = |ex: &&str| is_within_norm(ex, dir_norm) || is_within_norm(dir_norm, ex);
    let kept = exclusions.iter().filter(|ex| relevant(ex)).count();
    if kept == 0 {
        ActiveExclusions::Borrowed(&[])
    } else if kept == exclusions.len() {
        ActiveExclusions::Borrowed(exclusions)
    } else {
        ActiveExclusions::Owned(exclusions.iter().copied().filter(relevant).collect())
    }
}

/// Appends normalized `name` (lowercased, `/` -> `\`, trailing `\` trimmed
/// beyond 3 bytes) to `scratch` starting at `base_len`, matching `platform::norm`.
fn append_norm_name(scratch: &mut String, base_len: usize, name: &str) {
    scratch.truncate(base_len);
    if name.is_ascii() {
        scratch.extend(name.chars().map(|ch| match ch {
            '/' => '\\',
            _ => ch.to_ascii_lowercase(),
        }));
    } else {
        // Whole-string lowercasing, as `norm` does: a final Greek sigma
        // lowercases by its neighbours, so char by char would not match.
        scratch.push_str(&name.to_lowercase().replace('/', "\\"));
    }
    while scratch.len() > 3 && scratch.ends_with('\\') {
        scratch.pop();
    }
}

fn walk_dir(
    dir: &Path,
    rel: &str,
    depth: u32,
    kept_personal: &[&str],
    exclude: &[&str],
    ctx: &WalkContext<'_>,
) {
    if ctx.cancel.load(Relaxed) || depth > MAX_DEPTH {
        return;
    }

    let has_exclusions = !kept_personal.is_empty() || !exclude.is_empty();
    let dir_norm = if has_exclusions {
        norm(dir)
    } else {
        String::new()
    };
    let active_personal = prune_exclusions(kept_personal, &dir_norm);
    let active_exclude = prune_exclusions(exclude, &dir_norm);
    let active_personal_slice = active_personal.as_slice();
    let active_exclude_slice = active_exclude.as_slice();
    let check_exclusions = !active_personal_slice.is_empty() || !active_exclude_slice.is_empty();

    let mut scratch = if check_exclusions {
        let mut s = String::with_capacity(dir_norm.len() + 64);
        s.push_str(&dir_norm);
        if !s.is_empty() && !s.ends_with('\\') {
            s.push('\\');
        }
        s
    } else {
        String::new()
    };
    drop(dir_norm);
    let base_len = scratch.len();

    let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
    let only_files = ctx.finding.scope.only_files;
    let measured_at = ctx.finding.measured_at;

    let cancelled = ctx.workers.with_local(|worker| {
        let listed = list_dir(dir, &mut |e| {
            if ctx.cancel.load(Relaxed) {
                worker.res.cancelled = true;
                return;
            }
            if e.is_link {
                worker.res.skipped_links += 1;
                return;
            }

            if check_exclusions {
                let excluded = e.with_name(|name| {
                    append_norm_name(&mut scratch, base_len, name);
                    if active_personal_slice
                        .iter()
                        .any(|k| is_within_norm(&scratch, k))
                    {
                        worker.res.excluded_personal += 1;
                        return true;
                    }
                    if active_exclude_slice
                        .iter()
                        .any(|ex| is_within_norm(&scratch, ex))
                    {
                        worker.res.excluded_cache += 1;
                        return true;
                    }
                    false
                });
                if excluded {
                    return;
                }
            }

            if e.is_dir {
                if depth < MAX_DEPTH {
                    let child_rel = e.with_name(|name| join_rel(rel, name));
                    subdirs.push((e.join_to(dir), child_rel));
                }
                return;
            }

            if e.cloud {
                worker.res.skipped_cloud += 1;
                return;
            }

            let covered = if only_files.is_empty() {
                rules::covers(only_files, ctx.cutoff, "", e.mtime, e.ctime)
            } else {
                e.with_name(|name| rules::covers(only_files, ctx.cutoff, name, e.mtime, e.ctime))
            };
            if !covered {
                worker.res.excluded_by_age += 1;
                return;
            }

            if measured_at != 0
                && !(e.mtime != 0
                    && e.mtime < measured_at
                    && (e.ctime == 0 || e.ctime < measured_at))
            {
                worker.res.excluded_changed += 1;
                return;
            }

            worker.res.total_matched += 1;
            worker.res.total_bytes = worker.res.total_bytes.saturating_add(e.size);
            if worker.top.may_qualify(e.size) {
                let rel_path = e.with_name(|name| join_rel(rel, name));
                worker.top.push(PreviewItem {
                    rel_path,
                    bytes: e.size,
                    mtime: e.mtime,
                });
            }
        });

        if worker.res.cancelled {
            return true;
        }
        if let Err(e) = listed {
            if e.kind() == std::io::ErrorKind::NotFound {
                if depth == 0 {
                    worker.res.missing_roots += 1;
                }
            } else {
                worker.res.unreadable_dirs += 1;
            }
        }
        false
    });

    if cancelled || ctx.cancel.load(Relaxed) || subdirs.is_empty() {
        return;
    }

    drop(scratch);
    if subdirs.len() == 1 {
        let (sub_path, sub_rel) = subdirs.pop().unwrap();
        drop(subdirs);
        walk_dir(
            &sub_path,
            &sub_rel,
            depth + 1,
            active_personal_slice,
            active_exclude_slice,
            ctx,
        );
        return;
    }

    subdirs.into_par_iter().for_each(|(sub_path, sub_rel)| {
        walk_dir(
            &sub_path,
            &sub_rel,
            depth + 1,
            active_personal_slice,
            active_exclude_slice,
            ctx,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Action, Confidence, Group, PersonalData, Scope};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_finding(paths: Vec<PathBuf>) -> Finding {
        Finding {
            group: Group::CachesTemp,
            title: "Test finding".into(),
            app: "Test".into(),
            paths,
            bytes: 0,
            files: 0,
            newest: 0,
            confidence: Confidence::Verified,
            action: Action::Recycle,
            consequence: "Safe to remove.".into(),
            evidence: vec![],
            personal: vec![],
            inside: vec![],
            preselect: true,
            rebuilt: false,
            rule: Some("user-temp"),
            scope: Scope::default(),
            seen: vec![],
            measured_at: 0,
            unreadable: 0,
            exclude: vec![],
            denied: vec![],
            left_by: None,
        }
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "mopper-preview-test-{tag}-{}-{n}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn from_seen_uses_zero_disk_io_and_caps_to_largest() {
        // Non-existent path proves zero disk I/O is performed.
        let mut f = make_finding(vec![PathBuf::from("/nonexistent/mopper/thumbcache")]);
        f.rule = Some("thumbnails");
        f.action = Action::DeleteNow;
        f.scope = Scope {
            min_age_days: 0,
            only_files: &["thumbcache_", "iconcache_"],
        };
        f.seen = (0..250)
            .map(|i| (format!("thumbcache_{i:04}.db"), (i as u64 + 1) * 100))
            .collect();

        let cancel = AtomicBool::new(false);
        let res = preview_finding(&f, &[], 1_700_000_000, &cancel);
        assert!(res.from_seen);
        assert_eq!(res.total_matched, 250);
        assert_eq!(res.items.len(), PREVIEW_LIMIT);
        assert_eq!(res.items[0].rel_path, "thumbcache_0249.db");
        assert_eq!(res.items[0].bytes, 250 * 100);
        assert_eq!(res.items[PREVIEW_LIMIT - 1].rel_path, "thumbcache_0050.db");
        assert_eq!(res.items[PREVIEW_LIMIT - 1].bytes, 51 * 100);
        assert_eq!(res.unreadable_dirs, 0);
    }

    #[test]
    fn age_filter_matches_rules_covers_and_counts_newer_files() {
        let tmp = TempDir::new("age");
        let file_a = tmp.path().join("sample.tmp");
        fs::write(&file_a, vec![b'a'; 128]).unwrap();

        let meta = fs::metadata(&file_a).unwrap();
        let mtime = crate::model::unix_secs(meta.modified());

        let mut f = make_finding(vec![tmp.path().to_path_buf()]);
        f.scope = Scope {
            min_age_days: 7,
            only_files: &[],
        };
        let cancel = AtomicBool::new(false);

        // When `now` is only 1 day after mtime, the file is too new (< 7 days).
        let too_new = preview_finding(&f, &[], mtime + 86_400, &cancel);
        assert_eq!(too_new.total_matched, 0);
        assert!(too_new.items.is_empty());
        assert_eq!(too_new.excluded_by_age, 1);

        // When `now` is 10 days after mtime, the file is older than 7 days and matches.
        let old_enough = preview_finding(&f, &[], mtime + 10 * 86_400, &cancel);
        assert_eq!(old_enough.total_matched, 1);
        assert_eq!(old_enough.items.len(), 1);
        assert_eq!(old_enough.items[0].rel_path, "sample.tmp");
        assert_eq!(old_enough.items[0].bytes, 128);
        assert_eq!(old_enough.excluded_by_age, 0);
    }

    #[test]
    fn measured_at_excludes_files_changed_after_scan() {
        let tmp = TempDir::new("measured-at");
        let file_a = tmp.path().join("fresh.log");
        fs::write(&file_a, vec![b'x'; 64]).unwrap();
        let mtime = crate::model::unix_secs(fs::metadata(&file_a).unwrap().modified());

        let mut f = make_finding(vec![tmp.path().to_path_buf()]);
        f.measured_at = mtime; // mtime < measured_at is false -> excluded
        let cancel = AtomicBool::new(false);

        let res = preview_finding(&f, &[], mtime + 60, &cancel);
        assert_eq!(res.total_matched, 0);
        assert_eq!(res.excluded_changed, 1);

        // With measured_at strictly after mtime, the file is included.
        f.measured_at = mtime + 10;
        let res2 = preview_finding(&f, &[], mtime + 60, &cancel);
        assert_eq!(res2.total_matched, 1);
        assert_eq!(res2.excluded_changed, 0);
    }

    #[test]
    fn exclude_and_personal_paths_are_skipped_without_prefix_sibling_collisions() {
        let tmp = TempDir::new("exclude-personal");
        let saves = tmp.path().join("Saves");
        let saves_backup = tmp.path().join("SavesBackup");
        let cache = tmp.path().join("Cache");
        let cache2 = tmp.path().join("Cache2");
        fs::create_dir_all(&saves).unwrap();
        fs::create_dir_all(&saves_backup).unwrap();
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&cache2).unwrap();

        fs::write(saves.join("slot1.sav"), vec![1u8; 500]).unwrap();
        fs::write(saves_backup.join("keep_me_not.tmp"), vec![2u8; 200]).unwrap();
        fs::write(cache.join("data.bin"), vec![3u8; 400]).unwrap();
        fs::write(cache2.join("other.bin"), vec![4u8; 150]).unwrap();
        fs::write(tmp.path().join("root.tmp"), vec![5u8; 100]).unwrap();

        let mut f = make_finding(vec![tmp.path().to_path_buf()]);
        f.exclude = vec![cache.clone()];
        f.personal = vec![PersonalData {
            label: "Saves".into(),
            path: saves.clone(),
            bytes: 500,
        }];
        let kept_personal = vec![saves];
        let cancel = AtomicBool::new(false);

        let res = preview_finding(&f, &kept_personal, 2_000_000_000, &cancel);
        assert_eq!(res.excluded_personal, 1);
        assert_eq!(res.excluded_cache, 1);
        assert_eq!(res.total_matched, 3);
        let names: Vec<&str> = res.items.iter().map(|i| i.rel_path.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "SavesBackup/keep_me_not.tmp",
                "Cache2/other.bin",
                "root.tmp"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_skipped_without_following() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new("symlinks");
        let outside = TempDir::new("symlinks-outside");
        fs::write(outside.path().join("secret.txt"), vec![9u8; 1024]).unwrap();
        fs::write(tmp.path().join("real.tmp"), vec![1u8; 50]).unwrap();

        symlink(outside.path(), tmp.path().join("linked_dir")).unwrap();
        symlink(
            outside.path().join("secret.txt"),
            tmp.path().join("linked_file.txt"),
        )
        .unwrap();

        let f = make_finding(vec![tmp.path().to_path_buf()]);
        let cancel = AtomicBool::new(false);
        let res = preview_finding(&f, &[], 2_000_000_000, &cancel);

        assert_eq!(res.total_matched, 1);
        assert_eq!(res.items.len(), 1);
        assert_eq!(res.items[0].rel_path, "real.tmp");
        assert_eq!(res.skipped_links, 2);
    }

    #[test]
    fn large_folder_caps_memory_to_preview_limit_largest_items() {
        let tmp = TempDir::new("large");
        for i in 0..350usize {
            let p = tmp.path().join(format!("f_{i:04}.dat"));
            fs::write(&p, vec![0u8; i + 1]).unwrap();
        }
        let f = make_finding(vec![tmp.path().to_path_buf()]);
        let cancel = AtomicBool::new(false);
        let res = preview_finding(&f, &[], 2_000_000_000, &cancel);

        assert_eq!(res.total_matched, 350);
        assert_eq!(res.items.len(), PREVIEW_LIMIT);
        assert_eq!(res.items[0].bytes, 350);
        assert_eq!(
            res.items[PREVIEW_LIMIT - 1].bytes,
            (350 - PREVIEW_LIMIT + 1) as u64
        );
    }

    #[test]
    fn cancel_flag_stops_preview_walk_immediately() {
        let tmp = TempDir::new("cancel");
        fs::write(tmp.path().join("a.tmp"), b"hello").unwrap();
        let f = make_finding(vec![tmp.path().to_path_buf()]);
        let cancel = AtomicBool::new(true);
        let res = preview_finding(&f, &[], 2_000_000_000, &cancel);
        assert!(res.cancelled);
        assert!(res.items.is_empty());
    }

    fn run_in_pool<R: Send>(threads: usize, f: impl FnOnce() -> R + Send) -> R {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(f)
    }

    #[test]
    fn top_preview_may_qualify_and_merge_preserve_tie_breaking() {
        let zero = TopPreview::new(0);
        assert!(!zero.may_qualify(100));

        let mut a = TopPreview::new(3);
        assert!(a.may_qualify(10));
        a.push(PreviewItem {
            rel_path: "d.bin".into(),
            bytes: 100,
            mtime: 1,
        });
        a.push(PreviewItem {
            rel_path: "c.bin".into(),
            bytes: 100,
            mtime: 1,
        });
        a.push(PreviewItem {
            rel_path: "e.bin".into(),
            bytes: 200,
            mtime: 1,
        });
        assert!(!a.may_qualify(99));
        assert!(a.may_qualify(100));
        assert!(a.may_qualify(101));

        let mut b = TopPreview::new(3);
        b.push(PreviewItem {
            rel_path: "a.bin".into(),
            bytes: 100,
            mtime: 1,
        });
        b.push(PreviewItem {
            rel_path: "b.bin".into(),
            bytes: 100,
            mtime: 1,
        });
        b.push(PreviewItem {
            rel_path: "f.bin".into(),
            bytes: 50,
            mtime: 1,
        });

        a.merge(b);
        let sorted = a.into_sorted_vec();
        let summary: Vec<(&str, u64)> = sorted
            .iter()
            .map(|item| (item.rel_path.as_str(), item.bytes))
            .collect();
        assert_eq!(
            summary,
            vec![("e.bin", 200), ("a.bin", 100), ("b.bin", 100)]
        );
    }

    #[test]
    fn parallel_walk_matches_single_thread_across_tie_breaking_exclusions_and_filters() {
        let tmp = TempDir::new("parallel-parity");

        // Create 8 sibling subtrees so 4-thread Rayon pool fans out across workers.
        for b in 0..8usize {
            let sub = tmp.path().join(format!("branch_{b:02}"));
            fs::create_dir_all(&sub).unwrap();
            // 35 equal-byte files per branch (280 total > PREVIEW_LIMIT) to test tie-breaking.
            for i in 0..35usize {
                fs::write(sub.join(format!("tie_{i:03}.dat")), vec![0u8; 100]).unwrap();
            }
            // A couple of larger files and smaller files per branch.
            fs::write(sub.join("large.dat"), vec![1u8; 500 + b]).unwrap();
            fs::write(sub.join("small.dat"), vec![2u8; 10]).unwrap();
        }

        // Nested exclusions and sibling prefix names.
        let nested_saves = tmp.path().join("branch_01/deep/Saves");
        let nested_saves_backup = tmp.path().join("branch_01/deep/SavesBackup");
        let nested_cache = tmp.path().join("branch_02/deep/Cache");
        let nested_cache2 = tmp.path().join("branch_02/deep/Cache2");
        fs::create_dir_all(&nested_saves).unwrap();
        fs::create_dir_all(&nested_saves_backup).unwrap();
        fs::create_dir_all(&nested_cache).unwrap();
        fs::create_dir_all(&nested_cache2).unwrap();

        fs::write(nested_saves.join("slot.sav"), vec![3u8; 900]).unwrap();
        fs::write(nested_saves_backup.join("keep.tmp"), vec![4u8; 400]).unwrap();
        fs::write(nested_cache.join("entry.bin"), vec![5u8; 800]).unwrap();
        fs::write(nested_cache2.join("other.bin"), vec![6u8; 300]).unwrap();

        #[cfg(unix)]
        let _outside = {
            use std::os::unix::fs::symlink;
            let outside = TempDir::new("parallel-parity-outside");
            fs::write(outside.path().join("secret.txt"), vec![9u8; 2048]).unwrap();
            symlink(outside.path(), tmp.path().join("branch_03/linked_dir")).unwrap();
            symlink(
                outside.path().join("secret.txt"),
                tmp.path().join("branch_04/linked_file.txt"),
            )
            .unwrap();
            outside
        };

        let sample_mtime = crate::model::unix_secs(
            fs::metadata(tmp.path().join("branch_00/large.dat"))
                .unwrap()
                .modified(),
        );

        let mut f = make_finding(vec![tmp.path().to_path_buf()]);
        f.exclude = vec![nested_cache];
        let kept_personal = vec![nested_saves];
        let cancel = AtomicBool::new(false);

        // Full walk without measured_at exclusion.
        let single = run_in_pool(1, || {
            preview_finding(&f, &kept_personal, sample_mtime + 60, &cancel)
        });
        let parallel = run_in_pool(4, || {
            preview_finding(&f, &kept_personal, sample_mtime + 60, &cancel)
        });
        assert_eq!(single, parallel);
        assert_eq!(single.items.len(), PREVIEW_LIMIT);
        assert_eq!(single.excluded_personal, 1);
        assert_eq!(single.excluded_cache, 1);
        // 8 * (35 + 2) + 2 sibling-prefix files = 298 matched files.
        assert_eq!(single.total_matched, 298);
        #[cfg(unix)]
        assert_eq!(single.skipped_links, 2);

        // Verify equal-byte tie-breaking kept lexicographically earliest paths.
        // Top 10 items are the 8 `large.dat` (507..500) + `keep.tmp` (400) + `other.bin` (300).
        assert_eq!(single.items[0].rel_path, "branch_07/large.dat");
        assert_eq!(
            single.items[8].rel_path,
            "branch_01/deep/SavesBackup/keep.tmp"
        );
        assert_eq!(single.items[9].rel_path, "branch_02/deep/Cache2/other.bin");
        // Remaining 190 items are 100-byte ties, starting from branch_00/tie_000.dat.
        assert_eq!(single.items[10].bytes, 100);
        assert_eq!(single.items[10].rel_path, "branch_00/tie_000.dat");
        assert_eq!(single.items[PREVIEW_LIMIT - 1].bytes, 100);
        // 190th tie (0-indexed 189): 189 / 35 = 5, 189 % 35 = 14 -> branch_05/tie_014.dat.
        assert_eq!(
            single.items[PREVIEW_LIMIT - 1].rel_path,
            "branch_05/tie_014.dat"
        );

        // With measured_at excluding all newly written files, 1-thread and 4-thread match too.
        f.measured_at = sample_mtime;
        let single_changed = run_in_pool(1, || {
            preview_finding(&f, &kept_personal, sample_mtime + 60, &cancel)
        });
        let parallel_changed = run_in_pool(4, || {
            preview_finding(&f, &kept_personal, sample_mtime + 60, &cancel)
        });
        assert_eq!(single_changed, parallel_changed);
        assert_eq!(single_changed.total_matched, 0);
        assert_eq!(single_changed.excluded_changed, 298);
    }

    #[test]
    fn excluded_root_counts_direct_children_after_branch_pruning() {
        let tmp = TempDir::new("excluded-root");
        let personal_root = tmp.path().join("PersonalRoot");
        let cache_root = tmp.path().join("CacheRoot");
        fs::create_dir_all(&personal_root).unwrap();
        fs::create_dir_all(&cache_root).unwrap();
        fs::write(personal_root.join("a.sav"), vec![1u8; 10]).unwrap();
        fs::write(personal_root.join("b.sav"), vec![1u8; 20]).unwrap();
        fs::write(cache_root.join("c.bin"), vec![2u8; 30]).unwrap();

        let mut f = make_finding(vec![personal_root.clone(), cache_root.clone()]);
        f.exclude = vec![cache_root];
        let kept_personal = vec![personal_root];
        let cancel = AtomicBool::new(false);

        let single = run_in_pool(1, || {
            preview_finding(&f, &kept_personal, 2_000_000_000, &cancel)
        });
        let parallel = run_in_pool(4, || {
            preview_finding(&f, &kept_personal, 2_000_000_000, &cancel)
        });
        assert_eq!(single, parallel);
        assert_eq!(single.total_matched, 0);
        assert_eq!(single.excluded_personal, 2);
        assert_eq!(single.excluded_cache, 1);
    }

    #[test]
    fn max_depth_stops_recursion_at_limit() {
        let tmp = TempDir::new("max-depth");
        let mut cur = tmp.path().to_path_buf();
        for _ in 0..MAX_DEPTH {
            cur.push("d");
        }
        let too_deep = cur.join("d");
        fs::create_dir_all(&too_deep).unwrap();
        fs::write(cur.join("at_limit.bin"), vec![1u8; 64]).unwrap();
        fs::write(too_deep.join("past_limit.bin"), vec![2u8; 128]).unwrap();

        let f = make_finding(vec![tmp.path().to_path_buf()]);
        let cancel = AtomicBool::new(false);

        let single = run_in_pool(1, || preview_finding(&f, &[], 2_000_000_000, &cancel));
        let parallel = run_in_pool(4, || preview_finding(&f, &[], 2_000_000_000, &cancel));
        assert_eq!(single, parallel);
        assert_eq!(single.total_matched, 1);
        assert_eq!(single.items.len(), 1);
        assert!(single.items[0].rel_path.ends_with("/at_limit.bin"));
    }

    #[test]
    fn append_norm_name_matches_norm_for_any_name() {
        // "\u{3a3}" (capital sigma) lowercases differently at a word's end.
        for name in [
            "Plain.TXT",
            "\u{39f}\u{394}\u{39f}\u{3a3}",
            "\u{3a3}\u{391}\u{3a3}.Bak",
            "\u{130}stanbul",
            "\u{c9}T\u{c9}",
        ] {
            let mut scratch = String::from("c:\\users\\");
            let base_len = scratch.len();
            append_norm_name(&mut scratch, base_len, name);
            assert_eq!(scratch, norm(Path::new(&format!("C:\\Users\\{name}"))));
        }
    }

    #[test]
    fn parallel_cancellation_returns_cancelled_with_empty_items() {
        let tmp = TempDir::new("parallel-cancel");
        for b in 0..4usize {
            let sub = tmp.path().join(format!("b_{b}"));
            fs::create_dir_all(&sub).unwrap();
            fs::write(sub.join("f.tmp"), vec![0u8; 32]).unwrap();
        }
        let f = make_finding(vec![tmp.path().to_path_buf()]);
        let cancel = AtomicBool::new(true);
        let res = run_in_pool(4, || preview_finding(&f, &[], 2_000_000_000, &cancel));
        assert!(res.cancelled);
        assert!(res.items.is_empty());
    }

    #[test]
    fn missing_single_root_counts_as_missing_not_unreadable() {
        let tmp = TempDir::new("missing-single");
        let gone = tmp.path().join("already-recycled");
        let f = make_finding(vec![gone]);
        let cancel = AtomicBool::new(false);
        let res = preview_finding(&f, &[], 2_000_000_000, &cancel);
        assert_eq!(res.missing_roots, 1);
        assert_eq!(res.unreadable_dirs, 0);
        assert_eq!(res.total_matched, 0);
        assert!(res.items.is_empty());
        assert!(!res.cancelled);
    }

    #[test]
    fn mixed_roots_lists_surviving_files_and_counts_missing_root() {
        let tmp = TempDir::new("mixed-roots");
        let gone = tmp.path().join("gone-root");
        let alive = tmp.path().join("alive-root");
        fs::create_dir_all(&alive).unwrap();
        fs::write(alive.join("cache.bin"), vec![7u8; 256]).unwrap();

        let f = make_finding(vec![gone, alive]);
        let cancel = AtomicBool::new(false);
        let res = preview_finding(&f, &[], 2_000_000_000, &cancel);
        assert_eq!(res.missing_roots, 1);
        assert_eq!(res.unreadable_dirs, 0);
        assert_eq!(res.total_matched, 1);
        assert_eq!(res.total_bytes, 256);
        assert_eq!(res.items.len(), 1);
        assert_eq!(res.items[0].rel_path, "alive-root/cache.bin");
    }

    mod anchored_age_cutoff_tests {
        use super::*;
        use std::time::Duration;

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

        #[test]
        fn preview_anchors_age_cutoff_to_measured_at() {
            let tmp = TempDir::new("anchored-cutoff");
            let old = tmp.path().join("old.tmp");
            let crossed = tmp.path().join("crossed.tmp");
            fs::write(&old, vec![b'a'; 100]).unwrap();
            fs::write(&crossed, vec![b'b'; 200]).unwrap();

            let base_mtime = crate::model::unix_secs(fs::metadata(&old).unwrap().modified());
            // `old` is 8 days old at `measured_at`; `crossed` is 6 days old at
            // `measured_at` (excluded at scan time) and 8 days old at `now_unix`.
            set_mtime(&crossed, base_mtime + 2 * 86_400);

            let mut f = make_finding(vec![tmp.path().to_path_buf()]);
            f.scope = Scope {
                min_age_days: 7,
                only_files: &[],
            };
            f.measured_at = base_mtime + 8 * 86_400;

            let cancel = AtomicBool::new(false);
            let res = preview_finding(&f, &[], base_mtime + 10 * 86_400, &cancel);
            assert_eq!(res.total_matched, 1);
            assert_eq!(res.total_bytes, 100);
            assert_eq!(res.excluded_by_age, 1);
            assert_eq!(res.excluded_changed, 0);
            assert_eq!(res.items.len(), 1);
            assert_eq!(res.items[0].rel_path, "old.tmp");
        }

        #[test]
        fn preview_cutoff_never_looser_than_now_when_measured_at_is_in_future() {
            let tmp = TempDir::new("anchored-future");
            let old = tmp.path().join("old.tmp");
            let newer = tmp.path().join("newer.tmp");
            fs::write(&old, vec![b'a'; 100]).unwrap();
            fs::write(&newer, vec![b'b'; 200]).unwrap();

            let base_mtime = crate::model::unix_secs(fs::metadata(&old).unwrap().modified());
            set_mtime(&newer, base_mtime + 2 * 86_400);

            let mut f = make_finding(vec![tmp.path().to_path_buf()]);
            f.scope = Scope {
                min_age_days: 7,
                only_files: &[],
            };
            // Clock moved backwards after scan: measured_at > now_unix.
            f.measured_at = base_mtime + 12 * 86_400;

            let cancel = AtomicBool::new(false);
            let res = preview_finding(&f, &[], base_mtime + 8 * 86_400, &cancel);
            assert_eq!(res.total_matched, 1);
            assert_eq!(res.total_bytes, 100);
            assert_eq!(res.excluded_by_age, 1);
            assert_eq!(res.items.len(), 1);
            assert_eq!(res.items[0].rel_path, "old.tmp");
        }

        #[test]
        fn preview_small_measured_at_never_disables_age_filter() {
            let tmp = TempDir::new("anchored-small");
            let sample = tmp.path().join("sample.tmp");
            fs::write(&sample, vec![b'x'; 64]).unwrap();
            let base_mtime = crate::model::unix_secs(fs::metadata(&sample).unwrap().modified());

            let mut f = make_finding(vec![tmp.path().to_path_buf()]);
            f.scope = Scope {
                min_age_days: 7,
                only_files: &[],
            };
            f.measured_at = 100;

            let cancel = AtomicBool::new(false);
            let res = preview_finding(&f, &[], base_mtime + 10 * 86_400, &cancel);
            assert_eq!(res.total_matched, 0);
            assert_eq!(res.excluded_by_age, 1);
            assert_eq!(res.excluded_changed, 0);
        }
    }
}
