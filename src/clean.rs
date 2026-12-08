//! The only code in Mopper that deletes anything (decision 24).
//!
//! Build 2 cleans exactly one kind of finding: a catalog rule whose `cleanup`
//! switch is on (today only Explorer's thumbnail and icon cache). At the
//! moment of cleaning it checks again everything the scan relied on:
//!
//! - the finding comes from that rule and says "delete now";
//! - each folder is still one the rule points to on this PC, is a real folder
//!   and not a link to somewhere else;
//! - only files *directly* in that folder that `rules::covers` accepts are
//!   touched — the same test the scan used to measure them. Subfolders,
//!   links and every other file are left alone;
//! - a file that can't be deleted (usually because File Explorer has it open)
//!   is skipped and reported, never retried or forced.
//!
//! Deleted files are gone for good; they do not go to the Recycle Bin
//! (decision 10). The receipt reports what actually happened, next to what
//! the scan measured.

use crate::model::{Action, Finding};
use crate::platform::{self, norm, KnownDirs};
use crate::rules;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct Receipt {
    /// What the scan measured before cleaning.
    pub measured: u64,
    pub deleted_files: u64,
    pub deleted_bytes: u64,
    /// Files that were open or locked, with their sizes. Left in place.
    pub in_use: Vec<(String, u64)>,
    /// Anything else that went wrong, in plain words.
    pub problems: Vec<String>,
    pub free_before: Option<u64>,
    pub free_after: Option<u64>,
}

impl Receipt {
    pub fn in_use_bytes(&self) -> u64 {
        self.in_use.iter().map(|x| x.1).sum()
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
                "{} is no longer the folder Mopper scanned (it moved, or is now a link). Nothing was deleted. Scan again.",
                p.display()
            ),
        }
    }
}

/// Clean one finding. `drive_root` is only used to read free space.
pub fn clean(f: &Finding, dirs: &KnownDirs, drive_root: &Path) -> Result<Receipt, Refused> {
    let rule = f.rule.and_then(rules::by_id).filter(|r| r.cleanup);
    let Some(rule) = rule else { return Err(Refused::NotCleanable) };
    if f.action != Action::DeleteNow || f.scope.only_files != rule.only_files || f.scope.min_age_days != rule.min_age_days {
        return Err(Refused::NotCleanable);
    }
    // Every folder must still be one the rule points to, and a real folder.
    let allowed: Vec<String> = rule.patterns.iter().flat_map(|p| rules::expand(p, dirs)).map(|p| norm(&p)).collect();
    for p in &f.paths {
        if !allowed.contains(&norm(p)) || !real_folder(p) {
            return Err(Refused::FolderChanged(p.clone()));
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
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            // Not followed: a link reports itself, never its target.
            let Ok(meta) = e.metadata() else { continue };
            if !meta.file_type().is_file() || is_reparse(&meta) {
                continue;
            }
            let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            if !rules::covers(f.scope.only_files, cutoff, &name, mtime) {
                continue;
            }
            match fs::remove_file(e.path()) {
                Ok(()) => {
                    r.deleted_files += 1;
                    r.deleted_bytes += meta.len();
                }
                Err(err) if in_use(&err) => r.in_use.push((name, meta.len())),
                Err(err) => r.problems.push(format!("{name}: {err}")),
            }
        }
    }
    r.in_use.sort_by(|a, b| b.1.cmp(&a.1));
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

/// Open in another program, or locked. Windows: sharing violation (32),
/// lock violation (33), access denied (5, also returned for open files).
fn in_use(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(5 | 32 | 33)) || e.kind() == std::io::ErrorKind::PermissionDenied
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
        }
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

        let r = clean(&finding(vec![ex.clone()], "thumbnails"), &dirs, &base).unwrap();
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
