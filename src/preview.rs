//! On-demand, read-only, bounded scoped file preview for findings and leftovers.
//!
//! Runs only when the user clicks *Preview files* — never on the initial scan
//! hot path. Named-file rules (`Scope::only_files`) read directly from
//! `Finding::seen` with zero disk I/O; whole-folder and age-filtered findings
//! walk on a cancellable background thread using the exact same `rules::covers`,
//! `Scope`, `measured_at`, `exclude`, `personal`, no-link, and no-cloud rules
//! that `clean.rs` enforces.

use crate::model::Finding;
use crate::platform::{is_reparse, is_within};
use crate::rules;
use crate::walk::list_dir;
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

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

    let cutoff = f.scope.cutoff_at(now_unix);
    let multi_root = f.paths.len() > 1;
    let mut top = TopPreview::new(PREVIEW_LIMIT);
    let mut res = PreviewResult::default();

    for (idx, root) in f.paths.iter().enumerate() {
        if cancel.load(Relaxed) {
            res.cancelled = true;
            return res;
        }
        // Never follow a symlinked/junction root.
        match fs::symlink_metadata(root) {
            Ok(meta) if meta.file_type().is_symlink() || is_reparse(&meta) => {
                res.skipped_links += 1;
                continue;
            }
            Ok(meta) if !meta.is_dir() => continue,
            Ok(_) => {}
            Err(_) => {
                res.unreadable_dirs += 1;
                continue;
            }
        }
        let prefix = if multi_root {
            root_prefix(root, idx)
        } else {
            String::new()
        };
        walk_dir(
            root,
            &prefix,
            0,
            f,
            kept_personal,
            cutoff,
            cancel,
            &mut top,
            &mut res,
        );
        if res.cancelled {
            return res;
        }
    }

    res.items = top.into_sorted_vec();
    res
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
        format!("{prefix}/{name}")
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_dir(
    dir: &Path,
    rel: &str,
    depth: u32,
    f: &Finding,
    kept_personal: &[PathBuf],
    cutoff: u64,
    cancel: &AtomicBool,
    top: &mut TopPreview,
    res: &mut PreviewResult,
) {
    if cancel.load(Relaxed) {
        res.cancelled = true;
        return;
    }
    if depth > MAX_DEPTH {
        return;
    }

    let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
    let listed = list_dir(dir, &mut |e| {
        if cancel.load(Relaxed) {
            res.cancelled = true;
            return;
        }
        if e.is_link {
            res.skipped_links += 1;
            return;
        }
        let name = e.name_to_string();
        let child_path = dir.join(&name);

        if kept_personal.iter().any(|k| is_within(&child_path, k)) {
            res.excluded_personal += 1;
            return;
        }
        if f.exclude.iter().any(|ex| is_within(&child_path, ex)) {
            res.excluded_cache += 1;
            return;
        }

        if e.is_dir {
            if depth < MAX_DEPTH {
                subdirs.push((child_path, join_rel(rel, &name)));
            }
            return;
        }

        if e.cloud {
            res.skipped_cloud += 1;
            return;
        }

        if !rules::covers(f.scope.only_files, cutoff, &name, e.mtime, e.ctime) {
            res.excluded_by_age += 1;
            return;
        }

        if f.measured_at != 0
            && !(e.mtime != 0
                && e.mtime < f.measured_at
                && (e.ctime == 0 || e.ctime < f.measured_at))
        {
            res.excluded_changed += 1;
            return;
        }

        res.total_matched += 1;
        res.total_bytes = res.total_bytes.saturating_add(e.size);
        top.push(PreviewItem {
            rel_path: join_rel(rel, &name),
            bytes: e.size,
            mtime: e.mtime,
        });
    });

    if res.cancelled {
        return;
    }
    if listed.is_err() {
        res.unreadable_dirs += 1;
    }

    for (sub_path, sub_rel) in subdirs {
        if cancel.load(Relaxed) {
            res.cancelled = true;
            return;
        }
        walk_dir(
            &sub_path,
            &sub_rel,
            depth + 1,
            f,
            kept_personal,
            cutoff,
            cancel,
            top,
            res,
        );
        if res.cancelled {
            return;
        }
    }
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
}
