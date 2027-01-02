//! Leftovers of uninstalled apps (decision 11B).
//!
//! Mopper compares app folders in AppData, ProgramData and Program Files with
//! Windows' list of installed programs. A folder that matches nothing is a
//! *possible* leftover: Mopper cannot prove who owns it, so it is shown
//! unchecked with the reason (decision 9A).

use crate::platform::{self, is_within_norm, norm, AppSource, InstalledApp, KnownDirs};
use crate::walk::list_dir;
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Why a folder name is never treated as an app leftover, shared between
/// leftover discovery (`candidates`) and the folder inspector (`knowledge::explain`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtectedKind {
    WindowsComponent,
    PerUserPrograms,
    HardwareVendor,
    DeveloperRuntime,
    GenericName,
    Mopper,
}

/// Folders that belong to Windows itself, to shared runtimes, or to tools
/// that never appear in the installed-programs list.
///
/// Kept strictly sorted in ascending ASCII-lowercase order for binary search
/// in [`protected_kind`].
const PROTECTED: &[(&str, ProtectedKind)] = &[
    ("addons", ProtectedKind::GenericName),
    ("amd", ProtectedKind::HardwareVendor),
    ("app", ProtectedKind::GenericName),
    ("application data", ProtectedKind::WindowsComponent),
    ("apps", ProtectedKind::GenericName),
    ("assets", ProtectedKind::GenericName),
    ("asus", ProtectedKind::HardwareVendor),
    ("backup", ProtectedKind::GenericName),
    ("backups", ProtectedKind::GenericName),
    ("bin", ProtectedKind::GenericName),
    ("cache", ProtectedKind::GenericName),
    ("cache2", ProtectedKind::GenericName),
    ("caches", ProtectedKind::GenericName),
    ("cargo", ProtectedKind::DeveloperRuntime),
    ("common", ProtectedKind::GenericName),
    ("common files", ProtectedKind::WindowsComponent),
    ("comms", ProtectedKind::WindowsComponent),
    ("conda", ProtectedKind::DeveloperRuntime),
    ("config", ProtectedKind::GenericName),
    ("configs", ProtectedKind::GenericName),
    ("connecteddevicesplatform", ProtectedKind::WindowsComponent),
    ("crash reports", ProtectedKind::GenericName),
    ("crashdumps", ProtectedKind::WindowsComponent),
    ("crashpad", ProtectedKind::GenericName),
    ("crashreports", ProtectedKind::GenericName),
    ("d3dscache", ProtectedKind::WindowsComponent),
    ("data", ProtectedKind::GenericName),
    ("default", ProtectedKind::GenericName),
    ("dell", ProtectedKind::HardwareVendor),
    ("deno", ProtectedKind::DeveloperRuntime),
    ("desktop", ProtectedKind::WindowsComponent),
    ("deviceupdate", ProtectedKind::WindowsComponent),
    ("diagnostics", ProtectedKind::WindowsComponent),
    ("documents", ProtectedKind::WindowsComponent),
    ("dotnet", ProtectedKind::WindowsComponent),
    ("download", ProtectedKind::GenericName),
    ("downloads", ProtectedKind::GenericName),
    ("electron", ProtectedKind::DeveloperRuntime),
    ("electron-builder", ProtectedKind::DeveloperRuntime),
    ("elevateddiagnostics", ProtectedKind::WindowsComponent),
    ("extensions", ProtectedKind::GenericName),
    ("files", ProtectedKind::GenericName),
    ("fontconfig", ProtectedKind::WindowsComponent),
    ("go-build", ProtectedKind::DeveloperRuntime),
    ("gradle", ProtectedKind::DeveloperRuntime),
    ("gtk-3.0", ProtectedKind::DeveloperRuntime),
    ("history", ProtectedKind::WindowsComponent),
    ("hp", ProtectedKind::HardwareVendor),
    ("identities", ProtectedKind::WindowsComponent),
    ("iis", ProtectedKind::WindowsComponent),
    ("iis express", ProtectedKind::WindowsComponent),
    ("install", ProtectedKind::GenericName),
    ("installer", ProtectedKind::WindowsComponent),
    ("intel", ProtectedKind::HardwareVendor),
    ("internet explorer", ProtectedKind::WindowsComponent),
    ("java", ProtectedKind::DeveloperRuntime),
    ("jedi", ProtectedKind::DeveloperRuntime),
    ("lenovo", ProtectedKind::HardwareVendor),
    ("lib", ProtectedKind::GenericName),
    ("local", ProtectedKind::GenericName),
    ("locallow", ProtectedKind::GenericName),
    ("log", ProtectedKind::GenericName),
    ("logs", ProtectedKind::GenericName),
    ("media", ProtectedKind::GenericName),
    ("microsoft", ProtectedKind::WindowsComponent),
    ("microsoft help", ProtectedKind::WindowsComponent),
    ("microsoft office", ProtectedKind::WindowsComponent),
    ("microsoft sdks", ProtectedKind::WindowsComponent),
    (
        "microsoft update health tools",
        ProtectedKind::WindowsComponent,
    ),
    ("microsoft.net", ProtectedKind::WindowsComponent),
    ("microsoftedge", ProtectedKind::WindowsComponent),
    ("modifiablewindowsapps", ProtectedKind::WindowsComponent),
    // Mopper itself: its own folder holds the opt-in history (decision 19),
    // and Mopper is never listed among installed apps.
    ("mopper", ProtectedKind::Mopper),
    ("ms-playwright", ProtectedKind::DeveloperRuntime),
    ("msbuild", ProtectedKind::WindowsComponent),
    ("msecache", ProtectedKind::WindowsComponent),
    ("node-gyp", ProtectedKind::DeveloperRuntime),
    ("npm", ProtectedKind::DeveloperRuntime),
    ("npm-cache", ProtectedKind::DeveloperRuntime),
    ("nuget", ProtectedKind::DeveloperRuntime),
    ("nvidia", ProtectedKind::HardwareVendor),
    ("nvidia corporation", ProtectedKind::HardwareVendor),
    ("oracle", ProtectedKind::DeveloperRuntime),
    ("package cache", ProtectedKind::WindowsComponent),
    ("packagemanagement", ProtectedKind::WindowsComponent),
    ("packages", ProtectedKind::WindowsComponent),
    ("peerdistrepub", ProtectedKind::WindowsComponent),
    ("pip", ProtectedKind::DeveloperRuntime),
    ("placeholdertilelogofolder", ProtectedKind::WindowsComponent),
    ("plugins", ProtectedKind::GenericName),
    ("pnpm", ProtectedKind::DeveloperRuntime),
    ("pnpm-cache", ProtectedKind::DeveloperRuntime),
    ("pnpm-state", ProtectedKind::DeveloperRuntime),
    ("profiles", ProtectedKind::GenericName),
    ("programs", ProtectedKind::PerUserPrograms),
    ("publishers", ProtectedKind::WindowsComponent),
    ("pypa", ProtectedKind::DeveloperRuntime),
    ("realtek", ProtectedKind::HardwareVendor),
    ("reference assemblies", ProtectedKind::WindowsComponent),
    (
        "regid.1991-06.com.microsoft",
        ProtectedKind::WindowsComponent,
    ),
    ("resources", ProtectedKind::GenericName),
    ("roaming", ProtectedKind::GenericName),
    ("rustup", ProtectedKind::DeveloperRuntime),
    ("settings", ProtectedKind::GenericName),
    ("setup", ProtectedKind::GenericName),
    ("shared", ProtectedKind::GenericName),
    ("softwaredistribution", ProtectedKind::WindowsComponent),
    ("speech", ProtectedKind::WindowsComponent),
    ("squirreltemp", ProtectedKind::DeveloperRuntime),
    ("ssh", ProtectedKind::WindowsComponent),
    ("start menu", ProtectedKind::WindowsComponent),
    ("storage", ProtectedKind::GenericName),
    ("sun", ProtectedKind::DeveloperRuntime),
    ("system32", ProtectedKind::WindowsComponent),
    ("temp", ProtectedKind::WindowsComponent),
    ("templates", ProtectedKind::WindowsComponent),
    ("temporary files", ProtectedKind::GenericName),
    ("tmp", ProtectedKind::GenericName),
    ("tools", ProtectedKind::GenericName),
    ("uninstall information", ProtectedKind::WindowsComponent),
    ("update", ProtectedKind::GenericName),
    ("updater", ProtectedKind::GenericName),
    ("updates", ProtectedKind::GenericName),
    ("user", ProtectedKind::GenericName),
    ("users", ProtectedKind::GenericName),
    ("usoprivate", ProtectedKind::WindowsComponent),
    ("usoshared", ProtectedKind::WindowsComponent),
    ("uv", ProtectedKind::DeveloperRuntime),
    ("virtualstore", ProtectedKind::WindowsComponent),
    ("windows", ProtectedKind::WindowsComponent),
    ("windows defender", ProtectedKind::WindowsComponent),
    (
        "windows defender advanced threat protection",
        ProtectedKind::WindowsComponent,
    ),
    ("windows kits", ProtectedKind::WindowsComponent),
    ("windows mail", ProtectedKind::WindowsComponent),
    ("windows media player", ProtectedKind::WindowsComponent),
    ("windows nt", ProtectedKind::WindowsComponent),
    ("windows photo viewer", ProtectedKind::WindowsComponent),
    ("windows portable devices", ProtectedKind::WindowsComponent),
    ("windows security", ProtectedKind::WindowsComponent),
    ("windows sidebar", ProtectedKind::WindowsComponent),
    ("windowsapps", ProtectedKind::WindowsComponent),
    ("windowsholographicdevices", ProtectedKind::WindowsComponent),
    ("windowspowershell", ProtectedKind::WindowsComponent),
    ("yarn", ProtectedKind::DeveloperRuntime),
];

/// Returns the protected category for a top-level folder name, if it is never
/// treated as an app leftover.
pub fn protected_kind(name: &str) -> Option<ProtectedKind> {
    let idx = if name.is_ascii() {
        PROTECTED.binary_search_by(|&(entry, _)| {
            entry
                .bytes()
                .cmp(name.bytes().map(|b| b.to_ascii_lowercase()))
        })
    } else {
        let lower = name.to_lowercase();
        PROTECTED.binary_search_by(|&(entry, _)| entry.cmp(lower.as_str()))
    };
    idx.ok().map(|i| PROTECTED[i].1)
}

#[cfg(test)]
pub(crate) fn protected_entries() -> &'static [(&'static str, ProtectedKind)] {
    PROTECTED
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub path: PathBuf,
    pub name: String,
    /// Where it was found, in words, e.g. "Roaming AppData".
    pub place: &'static str,
}

/// Alphanumeric lowercase form used for fuzzy name comparison.
pub fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn folder_stem(name: &str) -> String {
    // Electron apps keep pending updates in "<app>-updater"; judge it by <app>.
    let lower = name.to_lowercase();
    let stem = lower
        .strip_suffix("-updater")
        .or_else(|| lower.strip_suffix("_updater"))
        .unwrap_or(&lower);
    squash(stem)
}

struct IndexedApp<'a> {
    app: &'a InstalledApp,
    location: Option<String>,
    name_sq: String,
    publisher_sq: String,
    name_first: Option<String>,
    publisher_first: Option<String>,
}

/// Precomputed normalized app fields for repeated [`owner`] lookups.
pub struct OwnerIndex<'a> {
    apps: Vec<IndexedApp<'a>>,
}

impl<'a> OwnerIndex<'a> {
    pub fn new(apps: &'a [InstalledApp]) -> Self {
        Self::build(apps, |app| app.location.as_deref().map(norm))
    }

    /// Like [`OwnerIndex::new`], but ignores overly broad `InstallLocation`
    /// entries (such as `C:\Program Files` or `C:\Users\<user>`) via
    /// [`crate::uninstall::own_folder`].
    pub fn with_dirs(apps: &'a [InstalledApp], dirs: &KnownDirs) -> Self {
        Self::build(apps, |app| {
            crate::uninstall::own_folder(app, dirs).map(|l| norm(&l))
        })
    }

    fn build(apps: &'a [InstalledApp], location: impl Fn(&InstalledApp) -> Option<String>) -> Self {
        let apps = apps
            .iter()
            .map(|app| IndexedApp {
                app,
                location: location(app),
                name_sq: squash(&app.name),
                publisher_sq: squash(&app.publisher),
                name_first: first_word(&app.name).filter(|w| w.len() >= 4),
                publisher_first: first_word(&app.publisher),
            })
            .collect();
        Self { apps }
    }

    /// Returns the installed app this folder most likely belongs to, if any.
    pub fn owner(&self, folder: &Path, name: &str) -> Option<&'a InstalledApp> {
        find_owner(folder, name, self.apps.iter())
    }
}

trait MatchableApp<'a> {
    fn app(&self) -> &'a InstalledApp;
    fn location_norm(&self) -> Option<Cow<'_, str>>;
    fn name_sq(&self) -> Cow<'_, str>;
    fn publisher_sq(&self) -> Cow<'_, str>;
    fn name_first(&self) -> Option<Cow<'_, str>>;
    fn publisher_first(&self) -> Option<Cow<'_, str>>;
}

impl<'a> MatchableApp<'a> for &IndexedApp<'a> {
    fn app(&self) -> &'a InstalledApp {
        self.app
    }

    fn location_norm(&self) -> Option<Cow<'_, str>> {
        self.location.as_deref().map(Cow::Borrowed)
    }

    fn name_sq(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.name_sq)
    }

    fn publisher_sq(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.publisher_sq)
    }

    fn name_first(&self) -> Option<Cow<'_, str>> {
        self.name_first.as_deref().map(Cow::Borrowed)
    }

    fn publisher_first(&self) -> Option<Cow<'_, str>> {
        self.publisher_first.as_deref().map(Cow::Borrowed)
    }
}

#[cfg(test)]
impl<'a> MatchableApp<'a> for &'a InstalledApp {
    fn app(&self) -> &'a InstalledApp {
        self
    }

    fn location_norm(&self) -> Option<Cow<'_, str>> {
        self.location.as_deref().map(|l| Cow::Owned(norm(l)))
    }

    fn name_sq(&self) -> Cow<'_, str> {
        Cow::Owned(squash(&self.name))
    }

    fn publisher_sq(&self) -> Cow<'_, str> {
        Cow::Owned(squash(&self.publisher))
    }

    fn name_first(&self) -> Option<Cow<'_, str>> {
        first_word(&self.name).map(Cow::Owned)
    }

    fn publisher_first(&self) -> Option<Cow<'_, str>> {
        first_word(&self.publisher).map(Cow::Owned)
    }
}

fn find_owner<'a, I>(folder: &Path, name: &str, mut apps: I) -> Option<&'a InstalledApp>
where
    I: ExactSizeIterator + Clone,
    I::Item: MatchableApp<'a>,
{
    if apps.len() == 0 {
        return None;
    }
    let folder_norm = norm(folder);
    // 1. An app is installed in (or contains) this folder.
    if let Some(a) = apps.clone().find(|a| {
        a.location_norm()
            .is_some_and(|l| is_within_norm(&l, &folder_norm) || is_within_norm(&folder_norm, &l))
    }) {
        return Some(a.app());
    }
    // 2. The folder name matches an app name or publisher.
    let f = folder_stem(name);
    if f.is_empty() {
        return None;
    }
    if f.len() < 3 {
        return apps
            .find(|a| a.publisher_first().as_deref() == Some(f.as_str()))
            .map(|a| a.app());
    }
    let close = |x: &str| !x.is_empty() && (x.contains(&f) || (x.len() >= 4 && f.contains(x)));
    apps.find(|a| {
        close(&a.name_sq())
            || close(&a.publisher_sq())
            || a.publisher_first().as_deref() == Some(f.as_str())
            || a.name_first()
                .is_some_and(|w| w.len() >= 4 && f.starts_with(w.as_ref()))
    })
    .map(|a| a.app())
}

/// Returns the installed app this folder most likely belongs to, if any.
#[cfg(test)]
pub fn owner<'a>(folder: &Path, name: &str, apps: &'a [InstalledApp]) -> Option<&'a InstalledApp> {
    find_owner(folder, name, apps.iter())
}

struct OwnLocationApp<'a> {
    app: &'a InstalledApp,
    dirs: &'a KnownDirs,
}

impl<'a> MatchableApp<'a> for OwnLocationApp<'a> {
    fn app(&self) -> &'a InstalledApp {
        self.app
    }

    fn location_norm(&self) -> Option<Cow<'_, str>> {
        crate::uninstall::own_folder(self.app, self.dirs).map(|l| Cow::Owned(norm(&l)))
    }

    fn name_sq(&self) -> Cow<'_, str> {
        Cow::Owned(squash(&self.app.name))
    }

    fn publisher_sq(&self) -> Cow<'_, str> {
        Cow::Owned(squash(&self.app.publisher))
    }

    fn name_first(&self) -> Option<Cow<'_, str>> {
        first_word(&self.app.name).map(Cow::Owned)
    }

    fn publisher_first(&self) -> Option<Cow<'_, str>> {
        first_word(&self.app.publisher).map(Cow::Owned)
    }
}

/// Like [`owner`], but ignores overly broad `InstallLocation` entries (such as
/// `C:\Program Files` or `C:\Users\<user>`) via [`crate::uninstall::own_folder`].
pub fn owner_with_dirs<'a>(
    folder: &Path,
    name: &str,
    apps: &'a [InstalledApp],
    dirs: &'a KnownDirs,
) -> Option<&'a InstalledApp> {
    find_owner(
        folder,
        name,
        apps.iter().map(|app| OwnLocationApp { app, dirs }),
    )
}

fn first_word(s: &str) -> Option<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .find(|w| !w.is_empty())
        .map(squash)
}

#[cfg_attr(not(windows), allow(dead_code))]
/// Publisher and app name from a Store package name such as
/// `ZzqLabs.ZzqTunes_1.2.3.0_x64__aaaaaaaaaaaaa` (made-up names; the
/// 13-character publisher ID after `__` is not read).
pub fn package_names(full: &str) -> Option<(String, String)> {
    let family = full.split('_').next()?.trim();
    if family.is_empty() {
        return None;
    }
    Some(match family.split_once('.') {
        Some((p, n)) if !n.is_empty() => (p.to_string(), n.to_string()),
        _ => (String::new(), family.to_string()),
    })
}

/// Start menu shortcuts, as apps. Portable and per-user apps often have one
/// even though they are missing from the installed-programs list.
pub fn shortcuts_cancellable(dirs: &KnownDirs, cancel: &AtomicBool) -> Vec<InstalledApp> {
    const NOT_APP_NAMES: &[&str] = &[
        "uninstall",
        "readme",
        "help",
        "website",
        "manual",
        "documentation",
        "license",
        "release notes",
        "changelog",
    ];
    let menu = |p: &Option<PathBuf>| {
        p.as_ref().map(|p| {
            p.join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
        })
    };
    let collect_tree = |root: &Path, cancel: &AtomicBool| -> Vec<InstalledApp> {
        let mut out: Vec<InstalledApp> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let visit = |dir: &Path,
                     folder: &str,
                     out: &mut Vec<InstalledApp>,
                     seen: &mut HashSet<String>,
                     subdirs: &mut Vec<(PathBuf, String)>| {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let _ = list_dir(dir, &mut |e| {
                if e.is_dir {
                    if !e.is_link {
                        subdirs.push((e.join_to(dir), e.name_to_string()));
                    }
                    return;
                }
                e.with_name(|name| {
                    let Some(stem) = name
                        .strip_suffix(".lnk")
                        .or_else(|| name.strip_suffix(".LNK"))
                    else {
                        return;
                    };
                    let lower = stem.to_lowercase();
                    if NOT_APP_NAMES.iter().any(|w| lower.contains(w)) || squash(stem).len() < 3 {
                        return;
                    }
                    if !seen.contains(stem) {
                        seen.insert(stem.to_string());
                        out.push(InstalledApp {
                            name: stem.into(),
                            publisher: folder.into(),
                            source: AppSource::Shortcut,
                            ..Default::default()
                        });
                    }
                });
            });
        };
        let mut level1 = Vec::new();
        visit(root, "", &mut out, &mut seen, &mut level1);
        for (d, name) in level1 {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let mut deeper = Vec::new();
            visit(&d, &name, &mut out, &mut seen, &mut deeper);
            for (d2, _) in deeper {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                visit(&d2, &name, &mut out, &mut seen, &mut Vec::new());
            }
        }
        out
    };
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let user_root = menu(&dirs.appdata);
    let common_root = menu(&dirs.programdata);
    let (mut out, common) = rayon::join(
        || {
            user_root
                .as_deref()
                .map(|r| collect_tree(r, cancel))
                .unwrap_or_default()
        },
        || {
            common_root
                .as_deref()
                .map(|r| collect_tree(r, cancel))
                .unwrap_or_default()
        },
    );
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    if !common.is_empty() {
        if out.is_empty() {
            return common;
        }
        let seen: HashSet<String> = out.iter().map(|a| a.name.clone()).collect();
        for app in common {
            if !seen.contains(&app.name) {
                out.push(app);
            }
        }
    }
    out
}

#[cfg(test)]
pub fn shortcuts(dirs: &KnownDirs) -> Vec<InstalledApp> {
    let cancel = AtomicBool::new(false);
    shortcuts_cancellable(dirs, &cancel)
}

/// "142 installed programs, 37 Store apps and 88 Start menu shortcuts".
pub fn compared_with(apps: &[InstalledApp]) -> String {
    let n = |s: AppSource| apps.iter().filter(|a| a.source == s).count();
    format!(
        "{} installed programs, {} Store apps and {} Start menu shortcuts Mopper compared it with",
        n(AppSource::Programs),
        n(AppSource::Store),
        n(AppSource::Shortcut)
    )
}

/// All apps Mopper knows about: installed programs, Store apps and Start menu
/// shortcuts.
pub fn known_apps(dirs: &KnownDirs) -> Vec<InstalledApp> {
    let cancel = AtomicBool::new(false);
    known_apps_cancellable(dirs, &cancel)
}

pub fn known_apps_cancellable(dirs: &KnownDirs, cancel: &AtomicBool) -> Vec<InstalledApp> {
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let (mut apps, menu_shortcuts) = rayon::join(
        || platform::installed_apps_cancellable(cancel),
        || shortcuts_cancellable(dirs, cancel),
    );
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    apps.extend(menu_shortcuts);
    apps
}

/// The folders apps keep their files in, with the wording Mopper uses to
/// describe each place.
pub fn roots(dirs: &KnownDirs) -> Vec<(PathBuf, &'static str)> {
    let mut places: Vec<(PathBuf, &'static str)> = Vec::new();
    let mut add = |p: &Option<PathBuf>, sub: Option<&str>, label: &'static str| {
        if let Some(p) = p {
            places.push((sub.map(|s| p.join(s)).unwrap_or_else(|| p.clone()), label));
        }
    };
    add(&dirs.appdata, None, "Roaming AppData");
    add(&dirs.local_appdata, None, "Local AppData");
    add(
        &dirs.local_appdata,
        Some("Programs"),
        "your per-user Programs folder",
    );
    add(&dirs.programdata, None, "ProgramData");
    add(&dirs.program_files, None, "Program Files");
    add(&dirs.program_files_x86, None, "Program Files (x86)");
    places
}

pub fn candidates(dirs: &KnownDirs) -> Vec<Candidate> {
    let cancel = AtomicBool::new(false);
    candidates_cancellable(dirs, &cancel)
}

pub fn candidates_cancellable(dirs: &KnownDirs, cancel: &AtomicBool) -> Vec<Candidate> {
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let per_root: Vec<Vec<Candidate>> = roots(dirs)
        .into_par_iter()
        .map(|(base, place)| {
            if cancel.load(Ordering::Relaxed) {
                return Vec::new();
            }
            let mut local = Vec::new();
            let _ = list_dir(&base, &mut |e| {
                if !e.is_dir || e.is_link {
                    return;
                }
                let keep = e.with_name(|name| {
                    !name.starts_with('.')
                        && !name.starts_with('{')
                        && protected_kind(name).is_none()
                });
                if !keep {
                    return;
                }
                local.push(Candidate {
                    path: e.join_to(&base),
                    name: e.name_to_string(),
                    place,
                });
            });
            local
        })
        .collect();
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let total = per_root.iter().map(Vec::len).sum();
    let mut out: Vec<Candidate> = Vec::with_capacity(total);
    let mut seen: HashSet<PathBuf> = HashSet::with_capacity(total);
    for list in per_root {
        for c in list {
            if seen.insert(c.path.clone()) {
                out.push(c);
            }
        }
    }
    out
}

/// Subfolder names that usually hold things people made or would miss.
pub fn personal_label(name: &str) -> Option<&'static str> {
    let l = name.to_lowercase();
    if l.starts_with("sav") && !l.contains("cache") {
        return Some("Saved progress");
    }
    match l.as_str() {
        "profiles" | "user data" | "userdata" => Some("Profile data"),
        "projects" | "documents" | "my documents" | "library" | "vault" | "notes" => {
            Some("Your files")
        }
        "backup" | "backups" => Some("Backups"),
        "screenshots" | "recordings" | "captures" | "videos" | "photos" => {
            Some("Media you created")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, publisher: &str, loc: Option<&str>) -> InstalledApp {
        InstalledApp {
            name: name.into(),
            publisher: publisher.into(),
            location: loc.map(PathBuf::from),
            ..Default::default()
        }
    }

    #[test]
    fn store_package_names() {
        // Synthetic package names: the publisher ID after `__` is not read,
        // so it is a placeholder, not a real app's ID.
        assert_eq!(
            package_names("ZzqLabs.ZzqTunes_1.2.3.0_x64__aaaaaaaaaaaaa"),
            Some(("ZzqLabs".into(), "ZzqTunes".into()))
        );
        assert_eq!(
            package_names("ZzqCorp.ZzqTerminal_1.21_x64__bbbbbbbbbbbbb"),
            Some(("ZzqCorp".into(), "ZzqTerminal".into()))
        );
        assert_eq!(
            package_names("Clipchamp_2.0_neutral__x"),
            Some(("".into(), "Clipchamp".into()))
        );
        assert_eq!(package_names(""), None);
        // A Store app's own folder is matched, so it is not called a leftover.
        let apps = vec![InstalledApp {
            name: "ZzqTunesMusic".into(),
            publisher: "ZzqTunesAB".into(),
            source: AppSource::Store,
            ..Default::default()
        }];
        assert!(owner(
            &PathBuf::from(r"C:\Users\a\AppData\Roaming\ZzqTunes"),
            "ZzqTunes",
            &apps
        )
        .is_some());
    }

    #[test]
    fn start_menu_shortcuts_count_as_apps() {
        let base = std::env::temp_dir().join(format!("mopper-lnk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let menu = base
            .join("Roaming")
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");
        std::fs::create_dir_all(menu.join("Obsidian Labs")).unwrap();
        std::fs::write(menu.join("Obsidian Labs").join("Obsidian.lnk"), b"").unwrap();
        std::fs::write(
            menu.join("Obsidian Labs").join("Uninstall Obsidian.lnk"),
            b"",
        )
        .unwrap();
        std::fs::write(menu.join("Krita.lnk"), b"").unwrap();
        std::fs::write(menu.join("notes.txt"), b"").unwrap();
        let dirs = KnownDirs {
            appdata: Some(base.join("Roaming")),
            ..Default::default()
        };
        let mut names: Vec<_> = shortcuts(&dirs)
            .into_iter()
            .map(|a| (a.name, a.publisher))
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                ("Krita".to_string(), "".to_string()),
                ("Obsidian".into(), "Obsidian Labs".into())
            ]
        );
        let apps = shortcuts(&dirs);
        assert!(owner(&base.join("Roaming").join("obsidian"), "obsidian", &apps).is_some());
        assert!(owner(&base.join("Roaming").join("krita"), "krita", &apps).is_some());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn generic_names_are_never_leftovers() {
        for n in ["Data", "Config", "Updates", "Crashpad", "User"] {
            assert_eq!(protected_kind(n), Some(ProtectedKind::GenericName), "{n}");
        }
        assert_eq!(
            protected_kind("Programs"),
            Some(ProtectedKind::PerUserPrograms)
        );
        assert_eq!(
            protected_kind("D3DSCache"),
            Some(ProtectedKind::WindowsComponent)
        );
        assert_eq!(
            protected_kind("NVIDIA"),
            Some(ProtectedKind::HardwareVendor)
        );
        assert_eq!(protected_kind("pip"), Some(ProtectedKind::DeveloperRuntime));
        assert_eq!(protected_kind("Mopper"), Some(ProtectedKind::Mopper));
        assert_eq!(protected_kind("OldThing"), None);
    }

    #[test]
    fn matches_installed_apps() {
        let apps = vec![
            app("Visual Studio Code", "Microsoft Corporation", None),
            app(
                "Steam",
                "Valve Corporation",
                Some(r"C:\Program Files (x86)\Steam"),
            ),
            app("Adobe Acrobat (64-bit)", "Adobe", None),
            app("JetBrains Toolbox", "JetBrains s.r.o.", None),
        ];
        let p = |s: &str| PathBuf::from(s);
        assert!(owner(&p(r"C:\Program Files (x86)\Steam"), "Steam", &apps).is_some());
        assert!(owner(&p(r"C:\Users\a\AppData\Roaming\Adobe"), "Adobe", &apps).is_some());
        assert!(owner(
            &p(r"C:\Users\a\AppData\Local\JetBrains"),
            "JetBrains",
            &apps
        )
        .is_some());
        assert!(owner(&p(r"C:\Users\a\AppData\Roaming\Code"), "Code", &apps).is_some());
        assert!(owner(&p(r"C:\Users\a\AppData\Roaming\Valve"), "Valve", &apps).is_some());
        assert!(owner(
            &p(r"C:\Users\a\AppData\Local\Blender Foundation"),
            "Blender Foundation",
            &apps
        )
        .is_none());
        assert!(owner(&p(r"C:\Users\a\AppData\Roaming\Zoom"), "Zoom", &apps).is_none());
        // Updater caches belong to the installed app they update.
        let apps = vec![app("Notion 3.1.0", "Notion Labs, Inc", None)];
        assert!(owner(
            &p(r"C:\Users\a\AppData\Local\notion-updater"),
            "notion-updater",
            &apps
        )
        .is_some());
        assert!(owner(
            &p(r"C:\Users\a\AppData\Local\figma-updater"),
            "figma-updater",
            &apps
        )
        .is_none());
    }

    #[test]
    fn personal_labels() {
        assert_eq!(personal_label("Saves"), Some("Saved progress"));
        assert_eq!(personal_label("SaveGames"), Some("Saved progress"));
        assert_eq!(personal_label("User Data"), Some("Profile data"));
        assert_eq!(personal_label("Cache"), None);
    }

    #[test]
    fn roots_returns_expected_paths_and_labels_in_order() {
        let base = PathBuf::from("/zzq");
        let dirs = KnownDirs {
            appdata: Some(base.join("Roaming")),
            local_appdata: Some(base.join("Local")),
            programdata: Some(base.join("ProgramData")),
            program_files: Some(base.join("Program Files")),
            program_files_x86: Some(base.join("Program Files (x86)")),
            ..Default::default()
        };
        assert_eq!(
            roots(&dirs),
            vec![
                (base.join("Roaming"), "Roaming AppData"),
                (base.join("Local"), "Local AppData"),
                (
                    base.join("Local").join("Programs"),
                    "your per-user Programs folder"
                ),
                (base.join("ProgramData"), "ProgramData"),
                (base.join("Program Files"), "Program Files"),
                (base.join("Program Files (x86)"), "Program Files (x86)"),
            ]
        );

        let partial = KnownDirs {
            appdata: Some(base.join("Roaming")),
            program_files: Some(base.join("Program Files")),
            ..Default::default()
        };
        assert_eq!(
            roots(&partial),
            vec![
                (base.join("Roaming"), "Roaming AppData"),
                (base.join("Program Files"), "Program Files"),
            ]
        );
        assert!(roots(&KnownDirs::default()).is_empty());
    }

    #[test]
    fn known_apps_includes_start_menu_shortcuts() {
        let base = std::env::temp_dir().join(format!("mopper-known-apps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let menu = base
            .join("Roaming")
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");
        std::fs::create_dir_all(menu.join("ZzqSuite")).unwrap();
        std::fs::write(menu.join("ZzqSuite").join("ZzqEditor.lnk"), b"").unwrap();
        let dirs = KnownDirs {
            appdata: Some(base.join("Roaming")),
            ..Default::default()
        };
        let apps = known_apps(&dirs);
        assert!(
            apps.iter().any(|a| a.name == "ZzqEditor"
                && a.publisher == "ZzqSuite"
                && a.source == AppSource::Shortcut),
            "expected Start menu shortcut in known_apps"
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn owner_index_matches_owner() {
        let apps = vec![
            // Appears first and matches by name in Pass 2, to test that a later Pass 1 path match still wins.
            app("Nova Studio", "Nova Labs", None),
            app(
                "Other Tool",
                "Other Corp",
                Some(r"C:\Program Files\Nova\Sub"),
            ),
            app("Visual Studio Code", "Microsoft Corporation", None),
            app(
                "Steam",
                "Valve Corporation",
                Some(r"C:\Program Files (x86)\Steam\"),
            ),
            app("Adobe Acrobat (64-bit)", "Adobe", None),
            app("JetBrains Toolbox", "JetBrains s.r.o.", None),
            app("Notion 3.1.0", "Notion Labs, Inc", None),
            app("Rooted App", "Root Corp", Some(r"D:\")),
            app("Short Pub App", "EA Games", None),
            app("Café Übung", "Straße GmbH", None),
            app("First Match One", "SharedPub Inc", None),
            app("First Match Two", "SharedPub Inc", None),
        ];
        let index = OwnerIndex::new(&apps);

        let cases: &[(&str, &str, Option<&str>)] = &[
            // Pass 1 path containment (exact, child, parent, trailing slash, drive root, slash/case normalization)
            (r"C:\Program Files (x86)\Steam", "Steam", Some("Steam")),
            (
                r"c:/program files (x86)/steam/userdata",
                "userdata",
                Some("Steam"),
            ),
            (r"C:\Program Files\Nova", "Nova", Some("Other Tool")), // Pass 1 beats earlier Pass 2 ("Nova Studio")
            (r"C:\Program Files\Nova2", "Unrelated", None),         // sibling prefix must not match
            (r"D:\SomeFolder", "Unrelated", Some("Rooted App")),    // drive root containment
            // Pass 2 fuzzy name, publisher, first_word, and updater suffixes
            (
                r"C:\Users\a\AppData\Roaming\Code",
                "Code",
                Some("Visual Studio Code"),
            ),
            (
                r"C:\Users\a\AppData\Roaming\Adobe",
                "Adobe",
                Some("Adobe Acrobat (64-bit)"),
            ),
            (
                r"C:\Users\a\AppData\Local\JetBrains",
                "JetBrains",
                Some("JetBrains Toolbox"),
            ),
            (r"C:\Users\a\AppData\Roaming\Valve", "Valve", Some("Steam")),
            (
                r"C:\Users\a\AppData\Local\notion-updater",
                "notion-updater",
                Some("Notion 3.1.0"),
            ),
            (
                r"C:\Users\a\AppData\Local\NOTION_UPDATER",
                "NOTION_UPDATER",
                Some("Notion 3.1.0"),
            ),
            (
                r"C:\Users\a\AppData\Local\figma-updater",
                "figma-updater",
                None,
            ),
            // First-match ordering preserved
            (
                r"C:\Users\a\AppData\Roaming\SharedPub",
                "SharedPub",
                Some("First Match One"),
            ),
            // Short squashed names (< 3 bytes)
            (
                r"C:\Users\a\AppData\Roaming\EA",
                "EA",
                Some("Short Pub App"),
            ),
            (r"C:\Users\a\AppData\Roaming\xy", "xy", None),
            (r"C:\Users\a\AppData\Roaming\---", "---", None),
            // Unicode case folding
            (
                r"C:\Users\a\AppData\Roaming\CAFÉ",
                "CAFÉ",
                Some("Café Übung"),
            ),
            (
                r"C:\Users\a\AppData\Roaming\übung",
                "übung",
                Some("Café Übung"),
            ),
            (
                r"C:\Users\a\AppData\Roaming\STRAßE",
                "STRAßE",
                Some("Café Übung"),
            ),
            // Unmatched
            (
                r"C:\Users\a\AppData\Local\Blender Foundation",
                "Blender Foundation",
                None,
            ),
            (r"C:\Users\a\AppData\Roaming\Zoom", "Zoom", None),
        ];

        for &(path, name, expected) in cases {
            let p = PathBuf::from(path);
            let got_owner = owner(&p, name, &apps).map(|a| a.name.as_str());
            let got_index = index.owner(&p, name).map(|a| a.name.as_str());
            assert_eq!(got_owner, expected, "owner mismatch for ({path}, {name})");
            assert_eq!(
                got_index, got_owner,
                "OwnerIndex mismatch for ({path}, {name})"
            );
        }

        // Empty apps slice
        let empty: Vec<InstalledApp> = Vec::new();
        let empty_index = OwnerIndex::new(&empty);
        let p = PathBuf::from(r"C:\Users\a\AppData\Roaming\Steam");
        assert!(owner(&p, "Steam", &empty).is_none());
        assert!(empty_index.owner(&p, "Steam").is_none());
    }

    #[test]
    fn non_removable_store_packages_still_protect_folders_and_appear_in_compared_with() {
        let apps = vec![
            InstalledApp {
                name: "VCLibs.140.00".into(),
                publisher: "Microsoft".into(),
                location: Some(PathBuf::from(
                    r"C:\Program Files\WindowsApps\Microsoft.VCLibs.140.00_14.0.33519.0_x64__8wekyb3d8bbwe",
                )),
                source: AppSource::Store,
                entry: None,
                removable: false,
            },
            InstalledApp {
                name: "StartMenuExperienceHost".into(),
                publisher: "Microsoft".into(),
                location: Some(PathBuf::from(
                    r"C:\Windows\SystemApps\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy",
                )),
                source: AppSource::Store,
                entry: None,
                removable: false,
            },
            InstalledApp {
                name: "Calculator".into(),
                publisher: "Microsoft".into(),
                location: Some(PathBuf::from(
                    r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_11.2405.2.0_x64__8wekyb3d8bbwe",
                )),
                source: AppSource::Store,
                entry: None,
                removable: true,
            },
        ];

        let idx = OwnerIndex::new(&apps);
        let vclibs_dir = PathBuf::from(
            r"C:\Program Files\WindowsApps\Microsoft.VCLibs.140.00_14.0.33519.0_x64__8wekyb3d8bbwe",
        );
        assert_eq!(
            owner(&vclibs_dir, "Microsoft.VCLibs.140.00", &apps).map(|a| a.name.as_str()),
            Some("VCLibs.140.00")
        );
        assert_eq!(
            idx.owner(&vclibs_dir, "Microsoft.VCLibs.140.00")
                .map(|a| a.name.as_str()),
            Some("VCLibs.140.00")
        );
        let start_dir = PathBuf::from(r"C:\Users\a\AppData\Local\StartMenuExperienceHost");
        assert_eq!(
            idx.owner(&start_dir, "StartMenuExperienceHost")
                .map(|a| a.name.as_str()),
            Some("StartMenuExperienceHost")
        );
        assert!(compared_with(&apps).contains("3 Store apps"));
    }

    #[test]
    fn protected_table_is_sorted_unique_ascii_lowercase() {
        let entries = protected_entries();
        assert_eq!(entries.len(), 144);
        for &(key, _) in entries {
            assert!(key.is_ascii(), "non-ASCII key in PROTECTED: {key}");
            assert_eq!(
                key,
                key.to_ascii_lowercase(),
                "non-lowercase key in PROTECTED: {key}"
            );
        }
        for w in entries.windows(2) {
            assert!(
                w[0].0 < w[1].0,
                "PROTECTED must be strictly ascending: {:?} >= {:?}",
                w[0].0,
                w[1].0
            );
        }
    }

    #[test]
    fn protected_kind_matches_all_entries_ascii_and_unicode() {
        for &(key, kind) in protected_entries() {
            assert_eq!(protected_kind(key), Some(kind), "exact: {key}");
            let upper = key.to_ascii_uppercase();
            assert_eq!(protected_kind(&upper), Some(kind), "upper: {upper}");
            let mixed: String = key
                .chars()
                .enumerate()
                .map(|(i, c)| {
                    if i % 2 == 0 {
                        c.to_ascii_uppercase()
                    } else {
                        c
                    }
                })
                .collect();
            assert_eq!(protected_kind(&mixed), Some(kind), "mixed: {mixed}");
        }
        // Boundary and unmatched ASCII inputs
        for name in ["", "!", "a", "addon", "addons2", "mopper2", "yarn2", "zzz"] {
            assert_eq!(protected_kind(name), None, "unmatched ASCII: {name}");
        }
        // Non-ASCII inputs: unmatched Unicode and Unicode-to-ASCII case folding (Kelvin sign U+212A -> 'k')
        assert_eq!(protected_kind("Café"), None);
        assert_eq!(protected_kind("ÜberApp"), None);
        assert_eq!(
            protected_kind("bac\u{212A}up"),
            Some(ProtectedKind::GenericName)
        );
    }

    #[test]
    fn candidates_deduplicates_paths_preserving_first_seen_order() {
        let base = std::env::temp_dir().join(format!("mopper-cand-dedup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let shared = base.join("Shared");
        let progdata = base.join("ProgramData");
        std::fs::create_dir_all(shared.join("AlphaApp")).unwrap();
        std::fs::create_dir_all(shared.join(".hidden")).unwrap();
        std::fs::create_dir_all(shared.join("{GUID}")).unwrap();
        std::fs::create_dir_all(shared.join("Microsoft")).unwrap();
        std::fs::create_dir_all(progdata.join("BetaApp")).unwrap();
        std::fs::write(shared.join("plain-file.txt"), b"").unwrap();

        // Point both appdata and local_appdata at `shared` so every directory in
        // `shared` is visited twice; the first root ("Roaming AppData") must win.
        let dirs = KnownDirs {
            appdata: Some(shared.clone()),
            local_appdata: Some(shared.clone()),
            programdata: Some(progdata.clone()),
            ..Default::default()
        };
        let got = candidates(&dirs);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].path, shared.join("AlphaApp"));
        assert_eq!(got[0].name, "AlphaApp");
        assert_eq!(got[0].place, "Roaming AppData");
        assert_eq!(got[1].path, progdata.join("BetaApp"));
        assert_eq!(got[1].name, "BetaApp");
        assert_eq!(got[1].place, "ProgramData");

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn shortcuts_deduplicates_stems_case_sensitively_preserving_first_seen() {
        let base = std::env::temp_dir().join(format!("mopper-lnk-dedup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let rel = Path::new("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");
        let user_menu = base.join("Roaming").join(&rel);
        let common_menu = base.join("ProgramData").join(&rel);

        std::fs::create_dir_all(user_menu.join("VendorA")).unwrap();
        std::fs::create_dir_all(common_menu.join("VendorB").join("Sub")).unwrap();

        // Same stem at top-level and inside a subfolder: top-level (empty publisher) wins.
        std::fs::write(user_menu.join("TopWins.lnk"), b"").unwrap();
        std::fs::write(user_menu.join("VendorA").join("TopWins.lnk"), b"").unwrap();
        // Same stem in user Start Menu and common Start Menu: user Start Menu (VendorA) wins.
        std::fs::write(user_menu.join("VendorA").join("SharedTool.lnk"), b"").unwrap();
        std::fs::write(common_menu.join("VendorB").join("SharedTool.LNK"), b"").unwrap();
        // Different casing in a separate subdirectory so case-insensitive filesystems
        // (Windows NTFS) do not overwrite `SharedTool.LNK`; case-sensitive deduplication keeps both.
        std::fs::write(
            common_menu
                .join("VendorB")
                .join("Sub")
                .join("sharedtool.lnk"),
            b"",
        )
        .unwrap();

        let dirs = KnownDirs {
            appdata: Some(base.join("Roaming")),
            programdata: Some(base.join("ProgramData")),
            ..Default::default()
        };
        let got = shortcuts(&dirs);
        let pairs: Vec<_> = got
            .iter()
            .map(|a| (a.name.as_str(), a.publisher.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("TopWins", ""),
                ("SharedTool", "VendorA"),
                ("sharedtool", "VendorB"),
            ]
        );

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn candidates_and_shortcuts_scale_to_1000_entries() {
        let base = std::env::temp_dir().join(format!("mopper-scale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let roaming = base.join("Roaming");
        let local = base.join("Local");
        let programs = local.join("Programs");
        let programdata = base.join("ProgramData");
        let pf = base.join("Program Files");
        let pf86 = base.join("Program Files (x86)");
        let root_dirs = [
            (&roaming, "Roaming AppData"),
            (&local, "Local AppData"),
            (&programs, "your per-user Programs folder"),
            (&programdata, "ProgramData"),
            (&pf, "Program Files"),
            (&pf86, "Program Files (x86)"),
        ];

        let mut expected_candidates = Vec::with_capacity(1000);
        for (dir, _) in &root_dirs {
            std::fs::create_dir_all(dir).unwrap();
        }
        // Distribute 1,000 candidate folders across all 6 roots plus a few protected folders.
        for i in 0..1000 {
            let (dir, place) = root_dirs[i % root_dirs.len()];
            let name = format!("SynthApp_{i:04}");
            let path = dir.join(&name);
            std::fs::create_dir_all(&path).unwrap();
            expected_candidates.push((path, name, place));
        }
        for (dir, _) in &root_dirs {
            std::fs::create_dir_all(dir.join("Microsoft")).unwrap();
            std::fs::create_dir_all(dir.join("Cache")).unwrap();
        }

        // Create 1,000 unique Start Menu shortcuts across user and common Start Menu roots,
        // plus duplicate stems in the second root that must be deduplicated.
        let rel = Path::new("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");
        let user_menu = roaming.join(&rel);
        let common_menu = programdata.join(&rel);
        std::fs::create_dir_all(user_menu.join("SuiteA")).unwrap();
        std::fs::create_dir_all(common_menu.join("SuiteB")).unwrap();
        let mut expected_shortcuts = Vec::with_capacity(1000);
        for i in 0..500 {
            let name = format!("ShortcutA_{i:04}");
            std::fs::write(user_menu.join("SuiteA").join(format!("{name}.lnk")), b"").unwrap();
            expected_shortcuts.push((name, "SuiteA".to_string()));
        }
        for i in 0..500 {
            let name = format!("ShortcutB_{i:04}");
            std::fs::write(common_menu.join("SuiteB").join(format!("{name}.lnk")), b"").unwrap();
            expected_shortcuts.push((name, "SuiteB".to_string()));
        }
        // Duplicate the first 50 stems into common_menu under SuiteB; SuiteA must win.
        for i in 0..50 {
            let name = format!("ShortcutA_{i:04}");
            std::fs::write(common_menu.join("SuiteB").join(format!("{name}.lnk")), b"").unwrap();
        }

        let dirs = KnownDirs {
            appdata: Some(roaming),
            local_appdata: Some(local),
            programdata: Some(programdata),
            program_files: Some(pf),
            program_files_x86: Some(pf86),
            ..Default::default()
        };

        let start = std::time::Instant::now();
        let got_candidates = candidates(&dirs);
        let got_shortcuts = shortcuts(&dirs);
        let elapsed = start.elapsed();

        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "1,000-entry candidates + shortcuts took {elapsed:?}"
        );

        let mut actual_candidates: Vec<_> = got_candidates
            .into_iter()
            .map(|c| (c.path, c.name, c.place))
            .collect();
        actual_candidates.sort();
        expected_candidates.sort();
        assert_eq!(actual_candidates, expected_candidates);

        let mut actual_shortcuts: Vec<_> = got_shortcuts
            .into_iter()
            .map(|a| (a.name, a.publisher))
            .collect();
        actual_shortcuts.sort();
        expected_shortcuts.sort();
        assert_eq!(actual_shortcuts, expected_shortcuts);

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn shortcuts_and_candidates_parallel_match_serial_canonical_order_and_cancel() {
        let base =
            std::env::temp_dir().join(format!("mopper-parallel-canonical-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let roaming = base.join("Roaming");
        let local = base.join("Local");
        let programs = local.join("Programs");
        let programdata = base.join("ProgramData");
        let pf = base.join("Program Files");
        let pf86 = base.join("Program Files (x86)");
        for d in [&roaming, &local, &programs, &programdata, &pf, &pf86] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::create_dir_all(roaming.join("AppRoam")).unwrap();
        std::fs::create_dir_all(local.join("AppLocal")).unwrap();
        std::fs::create_dir_all(programs.join("AppProg")).unwrap();
        std::fs::create_dir_all(programdata.join("AppData")).unwrap();
        std::fs::create_dir_all(pf.join("AppPF")).unwrap();
        std::fs::create_dir_all(pf86.join("AppPF86")).unwrap();

        let rel = Path::new("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");
        let user_menu = roaming.join(&rel);
        let common_menu = programdata.join(&rel);
        std::fs::create_dir_all(user_menu.join("SuiteA")).unwrap();
        std::fs::create_dir_all(common_menu.join("SuiteB")).unwrap();
        std::fs::write(user_menu.join("SuiteA").join("AlphaApp.lnk"), b"").unwrap();
        std::fs::write(user_menu.join("SuiteA").join("SharedApp.lnk"), b"").unwrap();
        std::fs::write(common_menu.join("SuiteB").join("SharedApp.lnk"), b"").unwrap();
        std::fs::write(common_menu.join("SuiteB").join("BetaApp.lnk"), b"").unwrap();

        let dirs = KnownDirs {
            appdata: Some(roaming),
            local_appdata: Some(local),
            programdata: Some(programdata),
            program_files: Some(pf),
            program_files_x86: Some(pf86),
            ..Default::default()
        };

        // Candidates preserve canonical root order: Roaming -> Local -> Local\Programs ->
        // ProgramData -> Program Files -> Program Files (x86).
        let got_candidates = candidates(&dirs);
        let places: Vec<&str> = got_candidates.iter().map(|c| c.place).collect();
        assert_eq!(
            places,
            vec![
                "Roaming AppData",
                "Local AppData",
                "your per-user Programs folder",
                "ProgramData",
                "Program Files",
                "Program Files (x86)",
            ]
        );

        // Shortcuts preserve canonical tree order (user Start Menu before common Start Menu)
        // and first-seen deduplication.
        let got_shortcuts = shortcuts(&dirs);
        let user_count = got_shortcuts
            .iter()
            .take_while(|a| a.publisher == "SuiteA")
            .count();
        assert_eq!(user_count, 2);
        assert_eq!(got_shortcuts.len(), 3);
        assert_eq!(got_shortcuts[2].name, "BetaApp");
        assert_eq!(got_shortcuts[2].publisher, "SuiteB");

        // Pre-cancelled calls return empty immediately.
        let cancel = AtomicBool::new(true);
        assert!(shortcuts_cancellable(&dirs, &cancel).is_empty());
        assert!(candidates_cancellable(&dirs, &cancel).is_empty());
        assert!(known_apps_cancellable(&dirs, &cancel).is_empty());

        std::fs::remove_dir_all(&base).unwrap();
    }

    mod owner_index_with_dirs_tests {
        use super::*;

        fn sample_dirs() -> KnownDirs {
            KnownDirs {
                appdata: Some(PathBuf::from(r"C:\Users\alice\AppData\Roaming")),
                local_appdata: Some(PathBuf::from(r"C:\Users\alice\AppData\Local")),
                programdata: Some(PathBuf::from(r"C:\ProgramData")),
                program_files: Some(PathBuf::from(r"C:\Program Files")),
                program_files_x86: Some(PathBuf::from(r"C:\Program Files (x86)")),
                userprofile: Some(PathBuf::from(r"C:\Users\alice")),
                windir: Some(PathBuf::from(r"C:\Windows")),
                ..Default::default()
            }
        }

        #[test]
        fn broad_roots_do_not_own_unrelated_folders_but_keep_name_and_publisher_matching() {
            let dirs = sample_dirs();
            let apps = vec![
                app("BroadPF", "BroadPFCorp", Some(r"C:\Program Files")),
                app(
                    "BroadPF86",
                    "BroadPF86Corp",
                    Some(r"C:\Program Files (x86)"),
                ),
                app("BroadPD", "BroadPDCorp", Some(r"C:\ProgramData")),
                app(
                    "BroadRoam",
                    "BroadRoamCorp",
                    Some(r"C:\Users\alice\AppData\Roaming"),
                ),
                app(
                    "BroadLocal",
                    "BroadLocalCorp",
                    Some(r"C:\Users\alice\AppData\Local"),
                ),
                app(
                    "BroadPerUser",
                    "BroadPerUserCorp",
                    Some(r"C:\Users\alice\AppData\Local\Programs"),
                ),
                app("BroadUser", "BroadUserCorp", Some(r"C:\Users\alice")),
                app("BroadUsers", "BroadUsersCorp", Some(r"C:\Users")),
                app("BroadWin", "BroadWinCorp", Some(r"C:\Windows\System32")),
            ];
            let index = OwnerIndex::with_dirs(&apps, &dirs);

            // Unrelated folders under every broad root must not be owned.
            for (path, name) in [
                (r"C:\Program Files\OrphanTool", "OrphanTool"),
                (r"C:\Program Files (x86)\OrphanOld", "OrphanOld"),
                (r"C:\ProgramData\OrphanData", "OrphanData"),
                (r"C:\Users\alice\AppData\Roaming\OrphanRoam", "OrphanRoam"),
                (r"C:\Users\alice\AppData\Local\OrphanLocal", "OrphanLocal"),
                (
                    r"C:\Users\alice\AppData\Local\Programs\OrphanPerUser",
                    "OrphanPerUser",
                ),
                (r"C:\Windows\System32\OrphanWin", "OrphanWin"),
            ] {
                let p = PathBuf::from(path);
                assert!(
                    index.owner(&p, name).is_none(),
                    "broad root should not own unrelated folder ({path}, {name})"
                );
            }

            // Apps whose broad location was dropped still match by name and publisher.
            assert_eq!(
                index
                    .owner(&PathBuf::from(r"C:\Program Files\BroadPF"), "BroadPF")
                    .map(|a| a.name.as_str()),
                Some("BroadPF")
            );
            assert_eq!(
                index
                    .owner(
                        &PathBuf::from(r"C:\Users\alice\AppData\Roaming\BroadPFCorp"),
                        "BroadPFCorp"
                    )
                    .map(|a| a.name.as_str()),
                Some("BroadPF")
            );
            assert_eq!(
                index
                    .owner(&PathBuf::from(r"C:\ProgramData\BroadUser"), "BroadUser")
                    .map(|a| a.name.as_str()),
                Some("BroadUser")
            );
        }

        #[test]
        fn specific_install_folders_and_other_drives_remain_owned() {
            let dirs = sample_dirs();
            let apps = vec![
                app("BroadApp", "BroadCorp", Some(r"C:\Program Files")),
                app(
                    "SpecificTool",
                    "SpecificCorp",
                    Some(r"C:\Program Files\SpecificVendor"),
                ),
                app(
                    "CustomDriveGame",
                    "CustomDriveCorp",
                    Some(r"D:\Games\StarVault"),
                ),
            ];
            let index = OwnerIndex::with_dirs(&apps, &dirs);

            assert_eq!(
                index
                    .owner(
                        &PathBuf::from(r"C:\Program Files\SpecificVendor"),
                        "SpecificVendor"
                    )
                    .map(|a| a.name.as_str()),
                Some("SpecificTool")
            );
            assert_eq!(
                index
                    .owner(&PathBuf::from(r"D:\Games\StarVault"), "StarVault")
                    .map(|a| a.name.as_str()),
                Some("CustomDriveGame")
            );
            assert_eq!(
                index
                    .owner(&PathBuf::from(r"D:\Games\StarVault\Mods"), "Mods")
                    .map(|a| a.name.as_str()),
                Some("CustomDriveGame")
            );
            assert!(index
                .owner(
                    &PathBuf::from(r"C:\Program Files\UnrelatedApp"),
                    "UnrelatedApp"
                )
                .is_none());
        }

        #[test]
        fn with_dirs_matches_owner_with_dirs_parity() {
            let dirs = sample_dirs();
            let apps = vec![
                app("BroadRootApp", "BroadRootCorp", Some(r"C:\Program Files")),
                app("BroadUserApp", "BroadUserCorp", Some(r"C:\Users\alice")),
                app(
                    "WindowsApp",
                    "WinVendor",
                    Some(r"C:\Windows\SystemApps\Something"),
                ),
                app(
                    "SpecificApp",
                    "SpecificVendor",
                    Some(r"C:\Program Files\SpecificDir"),
                ),
                app("DriveApp", "DriveVendor", Some(r"E:\CustomTools\DriveDir")),
                app("NameOnlyApp", "NameOnlyPub", None),
            ];
            let index = OwnerIndex::with_dirs(&apps, &dirs);

            let cases = [
                (r"C:\Program Files\Unrelated", "Unrelated"),
                (r"C:\Program Files\SpecificDir", "SpecificDir"),
                (r"C:\Program Files\SpecificDir\Sub", "Sub"),
                (r"C:\Program Files\BroadRootApp", "BroadRootApp"),
                (
                    r"C:\Users\alice\AppData\Roaming\BroadRootCorp",
                    "BroadRootCorp",
                ),
                (
                    r"C:\Users\alice\AppData\Local\UnrelatedLocal",
                    "UnrelatedLocal",
                ),
                (r"C:\Windows\SystemApps\Something", "Something"),
                (r"E:\CustomTools\DriveDir", "DriveDir"),
                (r"E:\CustomTools\OtherDir", "OtherDir"),
                (r"C:\ProgramData\NameOnlyApp", "NameOnlyApp"),
                (r"C:\ProgramData\NameOnlyPub", "NameOnlyPub"),
            ];

            for (path, name) in cases {
                let p = PathBuf::from(path);
                let expected = owner_with_dirs(&p, name, &apps, &dirs).map(|a| a.name.as_str());
                let actual = index.owner(&p, name).map(|a| a.name.as_str());
                assert_eq!(
                    actual, expected,
                    "OwnerIndex::with_dirs mismatch for ({path}, {name})"
                );
            }

            // Empty apps slice parity.
            let empty: Vec<InstalledApp> = Vec::new();
            let empty_index = OwnerIndex::with_dirs(&empty, &dirs);
            let p = PathBuf::from(r"C:\Program Files\SpecificDir");
            assert_eq!(
                empty_index
                    .owner(&p, "SpecificDir")
                    .map(|a| a.name.as_str()),
                owner_with_dirs(&p, "SpecificDir", &empty, &dirs).map(|a| a.name.as_str())
            );

            // Partial KnownDirs (None fields) parity.
            let partial_dirs = KnownDirs {
                program_files: Some(PathBuf::from(r"C:\Program Files")),
                ..Default::default()
            };
            let partial_index = OwnerIndex::with_dirs(&apps, &partial_dirs);
            for (path, name) in cases {
                let p = PathBuf::from(path);
                let expected =
                    owner_with_dirs(&p, name, &apps, &partial_dirs).map(|a| a.name.as_str());
                let actual = partial_index.owner(&p, name).map(|a| a.name.as_str());
                assert_eq!(
                    actual, expected,
                    "partial KnownDirs parity mismatch for ({path}, {name})"
                );
            }
        }
    }
}
