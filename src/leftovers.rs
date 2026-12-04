//! Leftovers of uninstalled apps (decision 11B).
//!
//! Mopper compares app folders in AppData, ProgramData and Program Files with
//! Windows' list of installed programs. A folder that matches nothing is a
//! *possible* leftover: Mopper cannot prove who owns it, so it is shown
//! unchecked with the reason (decision 9A).

use crate::platform::{is_within, InstalledApp, KnownDirs};
use crate::walk::list_dir;
use std::path::{Path, PathBuf};

/// Folders that belong to Windows itself, to shared runtimes, or to tools
/// that never appear in the installed-programs list.
const NEVER_LEFTOVER: &[&str] = &[
    // Windows and system components
    "microsoft", "windows", "packages", "temp", "programs", "comms", "connecteddevicesplatform",
    "crashdumps", "d3dscache", "peerdistrepub", "publishers", "virtualstore",
    "placeholdertilelogofolder", "diagnostics", "elevateddiagnostics", "history", "microsoft help",
    "packagemanagement", "microsoft.net", "microsoft sdks", "microsoft update health tools",
    "common files", "uninstall information", "internet explorer", "modifiablewindowsapps",
    "windowsapps", "windows nt", "windows mail", "windows media player", "windows photo viewer",
    "windows portable devices", "windows security", "windowspowershell", "windows sidebar",
    "windows defender", "windows defender advanced threat protection", "windows kits",
    "reference assemblies", "msbuild", "dotnet", "iis", "iis express", "package cache",
    "ssh", "usoprivate", "usoshared", "softwaredistribution", "windowsholographicdevices",
    "microsoftedge", "microsoft office", "application data", "desktop", "documents",
    "start menu", "templates", "cache", "caches", "logs", "fontconfig", "identities",
    "deviceupdate", "regid.1991-06.com.microsoft", "msecache", "installer", "system32",
    // Package managers and runtimes used from the command line
    "npm", "npm-cache", "pip", "pypa", "nuget", "yarn", "pnpm", "node-gyp", "go-build", "conda",
    "jedi", "pnpm-cache", "pnpm-state", "deno", "uv", "rustup", "cargo", "gradle", "gtk-3.0",
    "squirreltemp", "speech", "sun", "oracle", "java",
    // Developer download caches (Electron, Playwright), not apps
    "electron", "electron-builder", "ms-playwright",
    // Hardware vendors whose drivers are often listed under other names
    "intel", "amd", "nvidia", "nvidia corporation", "realtek", "dell", "hp", "lenovo", "asus",
];

#[derive(Debug, Clone)]
pub struct Candidate {
    pub path: PathBuf,
    pub name: String,
    /// Where it was found, in words, e.g. "Roaming AppData".
    pub place: &'static str,
}

/// Alphanumeric lowercase form used for fuzzy name comparison.
pub fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Returns the installed app this folder most likely belongs to, if any.
pub fn owner<'a>(folder: &Path, name: &str, apps: &'a [InstalledApp]) -> Option<&'a InstalledApp> {
    // Electron apps keep pending updates in "<app>-updater"; judge it by <app>.
    let lower = name.to_lowercase();
    let stem = lower.strip_suffix("-updater").or_else(|| lower.strip_suffix("_updater")).unwrap_or(&lower);
    let f = squash(stem);
    // 1. An app is installed in (or contains) this folder.
    if let Some(a) = apps.iter().find(|a| {
        a.location.as_deref().is_some_and(|l| is_within(l, folder) || is_within(folder, l))
    }) {
        return Some(a);
    }
    // 2. The folder name matches an app name or publisher.
    apps.iter().find(|a| {
        let n = squash(&a.name);
        let p = squash(&a.publisher);
        let close = |x: &str| {
            !x.is_empty()
                && ((f.len() >= 3 && x.contains(&f)) || (x.len() >= 4 && f.contains(x)))
        };
        close(&n) || close(&p) || first_word(&a.publisher).is_some_and(|w| w == f)
            || first_word(&a.name).is_some_and(|w| w.len() >= 4 && f.starts_with(&w))
    })
}

fn first_word(s: &str) -> Option<String> {
    s.split(|c: char| !c.is_alphanumeric()).find(|w| !w.is_empty()).map(squash)
}

pub fn candidates(dirs: &KnownDirs) -> Vec<Candidate> {
    let mut places: Vec<(PathBuf, &'static str)> = Vec::new();
    let mut add = |p: &Option<PathBuf>, sub: Option<&str>, label: &'static str| {
        if let Some(p) = p {
            places.push((sub.map(|s| p.join(s)).unwrap_or_else(|| p.clone()), label));
        }
    };
    add(&dirs.appdata, None, "Roaming AppData");
    add(&dirs.local_appdata, None, "Local AppData");
    add(&dirs.local_appdata, Some("Programs"), "your per-user Programs folder");
    add(&dirs.programdata, None, "ProgramData");
    add(&dirs.program_files, None, "Program Files");
    add(&dirs.program_files_x86, None, "Program Files (x86)");
    let mut out: Vec<Candidate> = Vec::new();
    for (base, place) in places {
        let _ = list_dir(&base, &mut |e| {
            let lower = e.name.to_lowercase();
            if !e.is_dir
                || e.is_link
                || e.name.starts_with('.')
                || e.name.starts_with('{')
                || NEVER_LEFTOVER.contains(&lower.as_str())
            {
                return;
            }
            let path = base.join(&e.name);
            if !out.iter().any(|c| c.path == path) {
                out.push(Candidate { path, name: e.name, place });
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
        "projects" | "documents" | "my documents" | "library" | "vault" | "notes" => Some("Your files"),
        "backup" | "backups" => Some("Backups"),
        "screenshots" | "recordings" | "captures" | "videos" | "photos" => Some("Media you created"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, publisher: &str, loc: Option<&str>) -> InstalledApp {
        InstalledApp { name: name.into(), publisher: publisher.into(), location: loc.map(PathBuf::from) }
    }

    #[test]
    fn matches_installed_apps() {
        let apps = vec![
            app("Visual Studio Code", "Microsoft Corporation", None),
            app("Steam", "Valve Corporation", Some(r"C:\Program Files (x86)\Steam")),
            app("Adobe Acrobat (64-bit)", "Adobe", None),
            app("JetBrains Toolbox", "JetBrains s.r.o.", None),
        ];
        let p = |s: &str| PathBuf::from(s);
        assert!(owner(&p(r"C:\Program Files (x86)\Steam"), "Steam", &apps).is_some());
        assert!(owner(&p(r"C:\Users\a\AppData\Roaming\Adobe"), "Adobe", &apps).is_some());
        assert!(owner(&p(r"C:\Users\a\AppData\Local\JetBrains"), "JetBrains", &apps).is_some());
        assert!(owner(&p(r"C:\Users\a\AppData\Roaming\Code"), "Code", &apps).is_some());
        assert!(owner(&p(r"C:\Users\a\AppData\Roaming\Valve"), "Valve", &apps).is_some());
        assert!(owner(&p(r"C:\Users\a\AppData\Local\Blender Foundation"), "Blender Foundation", &apps).is_none());
        assert!(owner(&p(r"C:\Users\a\AppData\Roaming\Zoom"), "Zoom", &apps).is_none());
        // Updater caches belong to the installed app they update.
        let apps = vec![app("Notion 3.1.0", "Notion Labs, Inc", None)];
        assert!(owner(&p(r"C:\Users\a\AppData\Local\notion-updater"), "notion-updater", &apps).is_some());
        assert!(owner(&p(r"C:\Users\a\AppData\Local\figma-updater"), "figma-updater", &apps).is_none());
    }

    #[test]
    fn personal_labels() {
        assert_eq!(personal_label("Saves"), Some("Saved progress"));
        assert_eq!(personal_label("SaveGames"), Some("Saved progress"));
        assert_eq!(personal_label("User Data"), Some("Profile data"));
        assert_eq!(personal_label("Cache"), None);
    }
}
