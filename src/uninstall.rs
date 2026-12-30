//! Uninstall an app, then clean what it left (job 2B; decision 27).
//!
//! Mopper starts the app's own uninstaller, the one Windows Settings runs,
//! only after you click *Uninstall* and confirm. It never removes an app
//! itself, never forces an uninstall and never touches the registry: the
//! uninstaller does the removing, with its own steps and questions. Mopper
//! then waits until Windows no longer lists the app, looks in the folders
//! where apps keep their files (AppData, ProgramData, Program Files) for those
//! that belonged to it and that no other app uses, and asks whether to send
//! them to the Recycle Bin. Your own files inside stay (decision 13); the
//! cleaning is `clean.rs`'s, with every check it makes for a leftover.
//!
//! Store apps are uninstalled in Settings › Apps: Mopper opens that page.

use crate::leftovers::{self, squash, OwnerIndex};
use crate::model::Finding;
use crate::platform::{self, is_within, InstalledApp, KnownDirs, NotStarted};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// How Mopper reaches Windows for this. Tests swap it.
#[derive(Clone, Copy)]
pub struct Os {
    /// Reads the app's uninstall command and starts it.
    pub start: fn(&InstalledApp) -> Result<Option<platform::UninstallProcess>, NotStarted>,
    /// Windows still lists the app as installed.
    pub listed: fn(&InstalledApp) -> bool,
    /// What is installed now: programs, Store apps and Start menu shortcuts.
    pub apps: fn(&KnownDirs) -> Vec<InstalledApp>,
}

pub const WINDOWS: Os = Os {
    start: start_on_windows,
    listed: listed_on_windows,
    apps: leftovers::known_apps,
};

fn start_on_windows(app: &InstalledApp) -> Result<Option<platform::UninstallProcess>, NotStarted> {
    let entry = app.entry.as_ref().ok_or_else(|| {
        NotStarted::Failed(crate::errors::UserError::plain(
            "Windows has no uninstaller for it.",
        ))
    })?;
    let cmd = platform::uninstall_command(entry)?;
    platform::start_uninstaller(&cmd)
}

fn listed_on_windows(app: &InstalledApp) -> bool {
    app.entry.as_ref().is_some_and(platform::still_listed)
}

/// What the app left, once Windows no longer lists it.
#[derive(Debug, Default)]
pub struct Left {
    /// Leftover rows, measured now, as the scan makes them.
    pub findings: Vec<Finding>,
    /// Folders that matched the app but that another installed app still
    /// uses (a publisher's shared folder, say): left alone, with why, in
    /// words ("Zzq Studio still uses it").
    pub shared: Vec<(PathBuf, String)>,
    /// Its install folder, still there, outside the folders Mopper looks in
    /// (on another drive, say). Mopper only shows it.
    pub elsewhere: Option<PathBuf>,
    /// What is installed now.
    pub apps: Vec<InstalledApp>,
}

/// The app's install folder, when it's a folder of its own: inside one of
/// those folders, not one of them, not above them and not in Windows. A
/// registry entry naming `C:\Program Files` itself must not make every
/// folder there the app's.
pub fn own_folder(app: &InstalledApp, dirs: &KnownDirs) -> Option<PathBuf> {
    let l = app.location.as_ref()?;
    let rs = leftovers::roots(dirs);
    let inside_a_root = rs
        .iter()
        .any(|(r, _)| is_within(l, r) && platform::norm(l) != platform::norm(r));
    let holds_a_root = rs.iter().any(|(r, _)| is_within(r, l))
        || dirs.userprofile.as_ref().is_some_and(|h| is_within(h, l));
    let windows = dirs.windir.as_ref().is_some_and(|w| is_within(l, w));
    (!holds_a_root && !windows)
        .then(|| l.clone())
        .filter(|_| inside_a_root || !rs.iter().any(|(r, _)| is_within(l, r)))
}

/// What `app` left, now that it's uninstalled: each folder where apps keep
/// their files that was its install folder or matches its name or
/// publisher, and that no app installed now matches (so a folder another
/// app shares is kept). Measured like a scan's leftovers, leaving out caches
/// that have a row of their own (`listed_caches`).
pub fn left_behind(
    app: &InstalledApp,
    now: Vec<InstalledApp>,
    dirs: &KnownDirs,
    listed_caches: &[(PathBuf, Option<u64>)],
    cancel: &AtomicBool,
) -> Left {
    let own = own_folder(app, dirs);
    let mine = InstalledApp {
        location: own.clone(),
        ..app.clone()
    };
    let mine_index = OwnerIndex::new(std::slice::from_ref(&mine));
    let mut now_index: Option<OwnerIndex<'_>> = None;
    let mut left = Left::default();
    for c in leftovers::candidates(dirs) {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if squash(&c.name).len() < 3 || mine_index.owner(&c.path, &c.name).is_none() {
            continue;
        }
        let now_index = now_index.get_or_insert_with(|| OwnerIndex::with_dirs(&now, dirs));
        if let Some(other) = now_index.owner(&c.path, &c.name) {
            // A shortcut the uninstaller left behind is matched by name only.
            let why = match other.source {
                platform::AppSource::Shortcut => format!(
                    "a Start menu shortcut named “{}” is still there",
                    other.name
                ),
                _ => format!("{} still uses it", other.name),
            };
            left.shared.push((c.path, why));
            continue;
        }
        let Some(mut f) =
            crate::scanner::leftover_finding(&c, &now, listed_caches, dirs, cancel, 0)
        else {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            continue;
        };
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let how = match own.as_deref() {
            Some(l) if platform::norm(l) == platform::norm(&c.path) => {
                "Windows gave this folder as where it was installed"
            }
            Some(l) if is_within(l, &c.path) => {
                "Windows gave a folder inside it as where it was installed"
            }
            Some(l) if is_within(&c.path, l) => {
                "it is inside the folder Windows gave as where it was installed"
            }
            _ => "the folder's name matches it",
        };
        f.evidence.insert(
            0,
            format!(
                "Windows listed {} as installed until you uninstalled it with Mopper, and {how}.",
                app.name
            ),
        );
        f.left_by = Some(app.name.clone());
        left.findings.push(f);
    }
    drop(now_index);
    // An install folder Mopper doesn't look in (another drive, say) that is
    // still there: shown, never cleaned.
    if !cancel.load(Ordering::Relaxed) {
        left.elsewhere = own
            .filter(|l| !leftovers::roots(dirs).iter().any(|(r, _)| is_within(l, r)))
            .filter(|l| std::fs::symlink_metadata(l).is_ok_and(|m| m.is_dir()))
            .filter(|l| !left.findings.iter().any(|f| is_within(l, &f.paths[0])));
    }
    left.apps = now;
    left
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn app(name: &str, publisher: &str, location: Option<&Path>) -> InstalledApp {
        InstalledApp {
            name: name.into(),
            publisher: publisher.into(),
            location: location.map(Path::to_path_buf),
            ..Default::default()
        }
    }

    #[test]
    fn finds_what_the_app_left_and_keeps_what_another_app_uses() {
        let base =
            std::env::temp_dir().join(format!("mopper-uninstall-left-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (roaming, local) = (base.join("Roaming"), base.join("Local"));
        let programs = local.join("Programs");
        for d in [
            roaming.join("ZzqPaint").join("Saves"),
            roaming.join("ZzqLabs"),
            programs.join("ZzqPaint"),
            roaming.join("Unrelated"),
            local.join("ZzqPaint").join("Cache"),
        ] {
            fs::create_dir_all(&d).unwrap();
        }
        fs::write(
            roaming.join("ZzqPaint").join("settings.json"),
            vec![1u8; 300],
        )
        .unwrap();
        fs::write(
            roaming.join("ZzqPaint").join("Saves").join("art.zzq"),
            vec![1u8; 700],
        )
        .unwrap();
        fs::write(roaming.join("ZzqLabs").join("shared.db"), vec![1u8; 50]).unwrap();
        fs::write(programs.join("ZzqPaint").join("paint.exe"), vec![1u8; 2000]).unwrap();
        fs::write(roaming.join("Unrelated").join("x"), vec![1u8; 10]).unwrap();
        fs::write(
            local.join("ZzqPaint").join("Cache").join("data_0"),
            vec![1u8; 4000],
        )
        .unwrap();
        let dirs = KnownDirs {
            appdata: Some(roaming.clone()),
            local_appdata: Some(local.clone()),
            ..Default::default()
        };

        let paint = app("ZzqPaint", "ZzqLabs", Some(&programs.join("ZzqPaint")));
        // Another app by the same publisher is still installed.
        let studio = app("Zzq Studio", "ZzqLabs", None);
        // ZzqPaint's cache has a row of its own (Chromium layout, say).
        let cache = local.join("ZzqPaint").join("Cache");
        let left = left_behind(
            &paint,
            vec![studio],
            &dirs,
            &[(cache.clone(), None)],
            &AtomicBool::new(false),
        );

        let mut got: Vec<(String, u64)> = left
            .findings
            .iter()
            .map(|f| {
                (
                    f.paths[0]
                        .strip_prefix(&base)
                        .unwrap()
                        .display()
                        .to_string(),
                    f.bytes,
                )
            })
            .collect();
        got.sort();
        let sep = std::path::MAIN_SEPARATOR;
        // Local\ZzqPaint holds only the cache, which has its own row: nothing
        // is left there to offer.
        assert_eq!(
            got,
            [
                (format!("Local{sep}Programs{sep}ZzqPaint"), 2000),
                (format!("Roaming{sep}ZzqPaint"), 1000)
            ]
        );
        assert!(left
            .findings
            .iter()
            .all(|f| f.group == crate::model::Group::Leftovers
                && f.rule == Some("leftover")
                && !f.default_selected()));
        let roam = left
            .findings
            .iter()
            .find(|f| f.paths[0] == roaming.join("ZzqPaint"))
            .unwrap();
        assert_eq!(roam.personal.len(), 1);
        assert!(
            roam.evidence[0]
                .contains("uninstalled it with Mopper, and the folder's name matches it"),
            "{:?}",
            roam.evidence
        );
        let inst = left
            .findings
            .iter()
            .find(|f| f.paths[0] == programs.join("ZzqPaint"))
            .unwrap();
        assert!(
            inst.evidence[0].contains("Windows gave this folder as where it was installed"),
            "{:?}",
            inst.evidence
        );
        // The publisher's folder another app still uses is kept, and says why.
        assert_eq!(
            left.shared,
            vec![(
                roaming.join("ZzqLabs"),
                "Zzq Studio still uses it".to_string()
            )]
        );
        // A shortcut the uninstaller left keeps the folder, and says so.
        let shortcut = InstalledApp {
            name: "ZzqPaint".into(),
            source: platform::AppSource::Shortcut,
            ..Default::default()
        };
        let kept = left_behind(
            &paint,
            vec![shortcut],
            &dirs,
            &[(cache.clone(), None)],
            &AtomicBool::new(false),
        );
        assert!(
            kept.shared.contains(&(
                roaming.join("ZzqPaint"),
                "a Start menu shortcut named “ZzqPaint” is still there".to_string()
            )),
            "{:?}",
            kept.shared
        );
        assert!(!kept
            .findings
            .iter()
            .any(|f| f.paths[0] == roaming.join("ZzqPaint")));
        assert!(left.elsewhere.is_none());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_registry_entry_naming_a_shared_folder_claims_nothing_by_location() {
        let base = PathBuf::from("/zzq");
        let dirs = KnownDirs {
            program_files: Some(base.join("Program Files")),
            local_appdata: Some(base.join("Users/me/AppData/Local")),
            userprofile: Some(base.join("Users/me")),
            windir: Some(base.join("Windows")),
            ..Default::default()
        };
        let own = |l: &str| own_folder(&app("A", "", Some(&base.join(l))), &dirs);
        assert_eq!(own("Program Files/A"), Some(base.join("Program Files/A")));
        assert_eq!(
            own("Users/me/AppData/Local/Programs/A"),
            Some(base.join("Users/me/AppData/Local/Programs/A"))
        );
        // On another drive: its own, shown but never cleaned.
        assert_eq!(own("Games/A"), Some(base.join("Games/A")));
        for shared in [
            "Program Files",
            "Users/me/AppData/Local",
            "Users/me",
            "Users",
            "",
            "Windows/System32",
        ] {
            assert_eq!(own(shared), None, "{shared}");
        }
    }

    #[test]
    fn left_behind_exits_early_when_cancelled() {
        let base = std::env::temp_dir().join(format!(
            "mopper-uninstall-left-cancel-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let roaming = base.join("Roaming");
        let elsewhere = base.join("Elsewhere").join("ZzqPaint");
        fs::create_dir_all(roaming.join("ZzqPaint")).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(roaming.join("ZzqPaint").join("data.bin"), vec![1u8; 4096]).unwrap();
        let dirs = KnownDirs {
            appdata: Some(roaming),
            ..Default::default()
        };
        let paint = app("ZzqPaint", "ZzqLabs", Some(&elsewhere));

        let left = left_behind(&paint, vec![], &dirs, &[], &AtomicBool::new(true));
        assert!(left.findings.is_empty(), "{:?}", left.findings);
        assert!(left.shared.is_empty(), "{:?}", left.shared);
        assert!(left.elsewhere.is_none(), "{:?}", left.elsewhere);
        fs::remove_dir_all(&base).unwrap();
    }

    mod broad_install_location_left_behind_tests {
        use super::*;

        #[test]
        fn remaining_broad_install_location_app_does_not_mark_leftover_as_shared() {
            let base = std::env::temp_dir()
                .join(format!("mopper-uninstall-broad-loc-{}", std::process::id()));
            let _ = fs::remove_dir_all(&base);

            let pf = base.join("Program Files");
            let roaming = base.join("Roaming");
            let uninstalled_dir = pf.join("ZzqRemovedApp");
            let shared_dir = roaming.join("ZzqSharedPub");
            fs::create_dir_all(&uninstalled_dir).unwrap();
            fs::create_dir_all(&shared_dir).unwrap();
            fs::write(uninstalled_dir.join("app.bin"), vec![1u8; 2048]).unwrap();
            fs::write(shared_dir.join("shared.cfg"), vec![1u8; 512]).unwrap();

            let dirs = KnownDirs {
                program_files: Some(pf.clone()),
                appdata: Some(roaming.clone()),
                userprofile: Some(base.clone()),
                ..Default::default()
            };

            let removed = app("ZzqRemovedApp", "ZzqSharedPub", Some(&uninstalled_dir));
            let remaining_broad = app("ZzqBroadTool", "ZzqOtherCorp", Some(&pf));
            let remaining_sibling = app("ZzqSiblingApp", "ZzqSharedPub", None);

            let left = left_behind(
                &removed,
                vec![remaining_broad, remaining_sibling],
                &dirs,
                &[],
                &AtomicBool::new(false),
            );

            let leftover = left
                .findings
                .iter()
                .find(|f| f.paths[0] == uninstalled_dir)
                .expect("uninstalled app folder must be offered as leftover");
            assert_eq!(leftover.group, crate::model::Group::Leftovers);
            assert_eq!(leftover.confidence, crate::model::Confidence::Possible);
            assert!(!leftover.default_selected());
            assert_eq!(leftover.left_by.as_deref(), Some("ZzqRemovedApp"));

            assert!(
                !left.shared.iter().any(|(p, _)| p == &uninstalled_dir),
                "broad-root remaining app must not claim uninstalled app folder as shared: {:?}",
                left.shared
            );
            assert_eq!(
                left.shared,
                vec![(shared_dir, "ZzqSiblingApp still uses it".to_string())]
            );

            let _ = fs::remove_dir_all(&base);
        }
    }
}
