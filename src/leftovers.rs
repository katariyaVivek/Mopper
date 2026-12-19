//! Leftovers of uninstalled apps (decision 11B).
//!
//! Mopper compares app folders in AppData, ProgramData and Program Files with
//! Windows' list of installed programs. A folder that matches nothing is a
//! *possible* leftover: Mopper cannot prove who owns it, so it is shown
//! unchecked with the reason (decision 9A).

use crate::platform::{self, is_within_norm, norm, AppSource, InstalledApp, KnownDirs};
use crate::walk::list_dir;
use std::borrow::Cow;
use std::path::{Path, PathBuf};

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
const PROTECTED: &[(&str, ProtectedKind)] = &[
    // Per-user Programs container
    ("programs", ProtectedKind::PerUserPrograms),
    // Windows and system components
    ("microsoft", ProtectedKind::WindowsComponent),
    ("windows", ProtectedKind::WindowsComponent),
    ("packages", ProtectedKind::WindowsComponent),
    ("temp", ProtectedKind::WindowsComponent),
    ("comms", ProtectedKind::WindowsComponent),
    ("connecteddevicesplatform", ProtectedKind::WindowsComponent),
    ("crashdumps", ProtectedKind::WindowsComponent),
    ("d3dscache", ProtectedKind::WindowsComponent),
    ("peerdistrepub", ProtectedKind::WindowsComponent),
    ("publishers", ProtectedKind::WindowsComponent),
    ("virtualstore", ProtectedKind::WindowsComponent),
    ("placeholdertilelogofolder", ProtectedKind::WindowsComponent),
    ("diagnostics", ProtectedKind::WindowsComponent),
    ("elevateddiagnostics", ProtectedKind::WindowsComponent),
    ("history", ProtectedKind::WindowsComponent),
    ("microsoft help", ProtectedKind::WindowsComponent),
    ("packagemanagement", ProtectedKind::WindowsComponent),
    ("microsoft.net", ProtectedKind::WindowsComponent),
    ("microsoft sdks", ProtectedKind::WindowsComponent),
    (
        "microsoft update health tools",
        ProtectedKind::WindowsComponent,
    ),
    ("common files", ProtectedKind::WindowsComponent),
    ("uninstall information", ProtectedKind::WindowsComponent),
    ("internet explorer", ProtectedKind::WindowsComponent),
    ("modifiablewindowsapps", ProtectedKind::WindowsComponent),
    ("windowsapps", ProtectedKind::WindowsComponent),
    ("windows nt", ProtectedKind::WindowsComponent),
    ("windows mail", ProtectedKind::WindowsComponent),
    ("windows media player", ProtectedKind::WindowsComponent),
    ("windows photo viewer", ProtectedKind::WindowsComponent),
    ("windows portable devices", ProtectedKind::WindowsComponent),
    ("windows security", ProtectedKind::WindowsComponent),
    ("windowspowershell", ProtectedKind::WindowsComponent),
    ("windows sidebar", ProtectedKind::WindowsComponent),
    ("windows defender", ProtectedKind::WindowsComponent),
    (
        "windows defender advanced threat protection",
        ProtectedKind::WindowsComponent,
    ),
    ("windows kits", ProtectedKind::WindowsComponent),
    ("reference assemblies", ProtectedKind::WindowsComponent),
    ("msbuild", ProtectedKind::WindowsComponent),
    ("dotnet", ProtectedKind::WindowsComponent),
    ("iis", ProtectedKind::WindowsComponent),
    ("iis express", ProtectedKind::WindowsComponent),
    ("package cache", ProtectedKind::WindowsComponent),
    ("ssh", ProtectedKind::WindowsComponent),
    ("usoprivate", ProtectedKind::WindowsComponent),
    ("usoshared", ProtectedKind::WindowsComponent),
    ("softwaredistribution", ProtectedKind::WindowsComponent),
    ("windowsholographicdevices", ProtectedKind::WindowsComponent),
    ("microsoftedge", ProtectedKind::WindowsComponent),
    ("microsoft office", ProtectedKind::WindowsComponent),
    ("application data", ProtectedKind::WindowsComponent),
    ("desktop", ProtectedKind::WindowsComponent),
    ("documents", ProtectedKind::WindowsComponent),
    ("start menu", ProtectedKind::WindowsComponent),
    ("templates", ProtectedKind::WindowsComponent),
    ("fontconfig", ProtectedKind::WindowsComponent),
    ("identities", ProtectedKind::WindowsComponent),
    ("deviceupdate", ProtectedKind::WindowsComponent),
    (
        "regid.1991-06.com.microsoft",
        ProtectedKind::WindowsComponent,
    ),
    ("msecache", ProtectedKind::WindowsComponent),
    ("installer", ProtectedKind::WindowsComponent),
    ("system32", ProtectedKind::WindowsComponent),
    ("speech", ProtectedKind::WindowsComponent),
    // Package managers and runtimes used from the command line
    ("npm", ProtectedKind::DeveloperRuntime),
    ("npm-cache", ProtectedKind::DeveloperRuntime),
    ("pip", ProtectedKind::DeveloperRuntime),
    ("pypa", ProtectedKind::DeveloperRuntime),
    ("nuget", ProtectedKind::DeveloperRuntime),
    ("yarn", ProtectedKind::DeveloperRuntime),
    ("pnpm", ProtectedKind::DeveloperRuntime),
    ("node-gyp", ProtectedKind::DeveloperRuntime),
    ("go-build", ProtectedKind::DeveloperRuntime),
    ("conda", ProtectedKind::DeveloperRuntime),
    ("jedi", ProtectedKind::DeveloperRuntime),
    ("pnpm-cache", ProtectedKind::DeveloperRuntime),
    ("pnpm-state", ProtectedKind::DeveloperRuntime),
    ("deno", ProtectedKind::DeveloperRuntime),
    ("uv", ProtectedKind::DeveloperRuntime),
    ("rustup", ProtectedKind::DeveloperRuntime),
    ("cargo", ProtectedKind::DeveloperRuntime),
    ("gradle", ProtectedKind::DeveloperRuntime),
    ("gtk-3.0", ProtectedKind::DeveloperRuntime),
    ("squirreltemp", ProtectedKind::DeveloperRuntime),
    ("sun", ProtectedKind::DeveloperRuntime),
    ("oracle", ProtectedKind::DeveloperRuntime),
    ("java", ProtectedKind::DeveloperRuntime),
    // Developer download caches (Electron, Playwright), not apps
    ("electron", ProtectedKind::DeveloperRuntime),
    ("electron-builder", ProtectedKind::DeveloperRuntime),
    ("ms-playwright", ProtectedKind::DeveloperRuntime),
    // Hardware vendors whose drivers are often listed under other names
    ("intel", ProtectedKind::HardwareVendor),
    ("amd", ProtectedKind::HardwareVendor),
    ("nvidia", ProtectedKind::HardwareVendor),
    ("nvidia corporation", ProtectedKind::HardwareVendor),
    ("realtek", ProtectedKind::HardwareVendor),
    ("dell", ProtectedKind::HardwareVendor),
    ("hp", ProtectedKind::HardwareVendor),
    ("lenovo", ProtectedKind::HardwareVendor),
    ("asus", ProtectedKind::HardwareVendor),
    // Generic names that say nothing about which app made them
    ("cache", ProtectedKind::GenericName),
    ("caches", ProtectedKind::GenericName),
    ("logs", ProtectedKind::GenericName),
    ("data", ProtectedKind::GenericName),
    ("config", ProtectedKind::GenericName),
    ("configs", ProtectedKind::GenericName),
    ("settings", ProtectedKind::GenericName),
    ("tmp", ProtectedKind::GenericName),
    ("log", ProtectedKind::GenericName),
    ("downloads", ProtectedKind::GenericName),
    ("download", ProtectedKind::GenericName),
    ("backup", ProtectedKind::GenericName),
    ("backups", ProtectedKind::GenericName),
    ("plugins", ProtectedKind::GenericName),
    ("common", ProtectedKind::GenericName),
    ("shared", ProtectedKind::GenericName),
    ("update", ProtectedKind::GenericName),
    ("updates", ProtectedKind::GenericName),
    ("updater", ProtectedKind::GenericName),
    ("crashpad", ProtectedKind::GenericName),
    ("crash reports", ProtectedKind::GenericName),
    ("crashreports", ProtectedKind::GenericName),
    ("user", ProtectedKind::GenericName),
    ("users", ProtectedKind::GenericName),
    ("default", ProtectedKind::GenericName),
    ("app", ProtectedKind::GenericName),
    ("apps", ProtectedKind::GenericName),
    ("bin", ProtectedKind::GenericName),
    ("lib", ProtectedKind::GenericName),
    ("tools", ProtectedKind::GenericName),
    ("local", ProtectedKind::GenericName),
    ("roaming", ProtectedKind::GenericName),
    ("locallow", ProtectedKind::GenericName),
    ("storage", ProtectedKind::GenericName),
    ("files", ProtectedKind::GenericName),
    ("media", ProtectedKind::GenericName),
    ("assets", ProtectedKind::GenericName),
    ("resources", ProtectedKind::GenericName),
    ("profiles", ProtectedKind::GenericName),
    ("extensions", ProtectedKind::GenericName),
    ("addons", ProtectedKind::GenericName),
    ("cache2", ProtectedKind::GenericName),
    ("temporary files", ProtectedKind::GenericName),
    ("setup", ProtectedKind::GenericName),
    ("install", ProtectedKind::GenericName),
    // Mopper itself: its own folder holds the opt-in history (decision 19),
    // and Mopper is never listed among installed apps.
    ("mopper", ProtectedKind::Mopper),
];

/// Returns the protected category for a top-level folder name, if it is never
/// treated as an app leftover.
pub fn protected_kind(name: &str) -> Option<ProtectedKind> {
    let lower = name.to_lowercase();
    PROTECTED
        .iter()
        .find(|&&(n, _)| n == lower)
        .map(|&(_, kind)| kind)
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
        let apps = apps
            .iter()
            .map(|app| IndexedApp {
                app,
                location: app.location.as_deref().map(norm),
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
pub fn owner<'a>(folder: &Path, name: &str, apps: &'a [InstalledApp]) -> Option<&'a InstalledApp> {
    find_owner(folder, name, apps.iter())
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
pub fn shortcuts(dirs: &KnownDirs) -> Vec<InstalledApp> {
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
    let mut out: Vec<InstalledApp> = Vec::new();
    let visit = |dir: &Path,
                 folder: &str,
                 out: &mut Vec<InstalledApp>,
                 subdirs: &mut Vec<(PathBuf, String)>| {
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
                if !out.iter().any(|a| a.name == stem) {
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
    for root in [menu(&dirs.appdata), menu(&dirs.programdata)]
        .into_iter()
        .flatten()
    {
        let mut level1 = Vec::new();
        visit(&root, "", &mut out, &mut level1);
        for (d, name) in level1 {
            let mut deeper = Vec::new();
            visit(&d, &name, &mut out, &mut deeper);
            for (d2, _) in deeper {
                visit(&d2, &name, &mut out, &mut Vec::new());
            }
        }
    }
    out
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
    let mut apps = platform::installed_apps();
    apps.extend(shortcuts(dirs));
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
    let mut out: Vec<Candidate> = Vec::new();
    for (base, place) in roots(dirs) {
        let _ = list_dir(&base, &mut |e| {
            if !e.is_dir || e.is_link {
                return;
            }
            let keep = e.with_name(|name| {
                !name.starts_with('.') && !name.starts_with('{') && protected_kind(name).is_none()
            });
            if !keep {
                return;
            }
            let path = e.join_to(&base);
            if !out.iter().any(|c| c.path == path) {
                out.push(Candidate {
                    path,
                    name: e.name_to_string(),
                    place,
                });
            }
        });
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
}
