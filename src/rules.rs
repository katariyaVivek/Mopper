//! Catalog of known disposable locations (decision 11A: rebuildable caches and
//! temporary files). Every entry carries the consequence and evidence text the
//! inspector shows, so the explanation is reviewed together with the rule.

use crate::model::Action;
use crate::platform::{is_within, rel_comps, KnownDirs};
use crate::walk::list_dir;
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

pub struct Rule {
    /// Stable id, used by cleanup and in tests. Never shown.
    pub id: &'static str,
    pub title: &'static str,
    pub app: &'static str,
    /// `%VAR%\a\b`; a `*` component matches every subfolder. Empty for the
    /// rules that only authorise cleanup of findings made elsewhere
    /// (Chromium caches, app leftovers).
    pub patterns: &'static [&'static str],
    pub consequence: &'static str,
    pub evidence: &'static str,
    /// Ticked by default. False for verified items someone may still want.
    pub preselect: bool,
    /// The app or Windows recreates this data on its own. Decides what
    /// cleanup does (decision 10): rebuilt data is deleted for good, anything
    /// else goes to the Recycle Bin. See [`Rule::action`].
    pub rebuilt: bool,
    /// Count only files older than this many days (0 = all).
    pub min_age_days: u32,
    /// When set, count only files directly in the folder whose lowercase
    /// name starts with one of these prefixes; nothing else is touched.
    pub only_files: &'static [&'static str],
    /// Built, reviewed and tested for cleanup. Whether this build cleans it
    /// is [`Rule::may_clean`]: decision 24 cleans the thumbnail cache,
    /// decision 25 ([`DECISION_25`]) cleans the rest of the first checklist,
    /// and decision 28 ([`DECISION_28`]) gates developer caches.
    pub cleanup: bool,
    /// Developer or package-manager cache gated behind [`DECISION_28`].
    pub dev_cache: bool,
    /// Programs (lowercase `.exe` names) that use this data. Cleanup is
    /// refused while one of them is running, so nothing is pulled from under
    /// an open app.
    pub close_first: &'static [&'static str],
    /// Why Mopper doesn't clean this, shown when cleanup is off.
    pub hold: &'static str,
}

/// Shown for rules whose files only an administrator can delete. Windows'
/// own Storage settings clean them (decision 18 lets Mopper open it).
pub const ADMIN_ONLY: &str = "Only an administrator can delete these files, so Mopper leaves them. Windows cleans them itself: Storage settings › Temporary files.";

/// Decision 25, confirmed by the owner on 2026-12-14 (`docs/decisions.md`,
/// *Decision 25, as built*; CLAUDE.md): clean every rule whose `cleanup`
/// switch is on. `false` goes back to decision 24, the thumbnail cache only;
/// the other rows can then be ticked to preview them and say cleaning them
/// comes in a later build. Tests run with every `cleanup` rule on either way.
pub const DECISION_25: bool = true;

/// Decision 28 (`docs/decisions.md`, *Developer caches, as built*): clean
/// verified developer and package-manager caches. Stays `false` (read-only)
/// until the owner explicitly approves destructive cleanup (CLAUDE.md;
/// decision 11).
pub const DECISION_28: bool = false;

#[cfg(test)]
thread_local! {
    static TEST_DECISION_28: std::cell::Cell<bool> = const { std::cell::Cell::new(DECISION_28) };
}

/// Tests only: run `f` with the developer-cache cleanup gate set to `enabled`,
/// restoring the previous value even if `f` panics.
#[cfg(test)]
pub(crate) fn with_dev_cache_cleanup<T>(enabled: bool, f: impl FnOnce() -> T) -> T {
    TEST_DECISION_28.with(|c| {
        let prev = c.replace(enabled);
        struct Guard<'a>(&'a std::cell::Cell<bool>, bool);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.set(self.1);
            }
        }
        let _guard = Guard(c, prev);
        f()
    })
}

impl Rule {
    /// What cleanup does with what this rule measures (decision 10).
    pub fn action(&self) -> Action {
        if self.rebuilt {
            Action::DeleteNow
        } else {
            Action::Recycle
        }
    }

    /// Whether this build cleans what the rule measures. Tests run with
    /// decision 25's rules on, so the cleaner is tested for all of them;
    /// developer caches stay off unless a test enables `DECISION_28` via
    /// [`with_dev_cache_cleanup`].
    pub fn may_clean(&self) -> bool {
        #[cfg(test)]
        let dev = TEST_DECISION_28.with(std::cell::Cell::get);
        #[cfg(not(test))]
        let dev = DECISION_28;
        self.may_clean_when(DECISION_25 || cfg!(test), dev)
    }

    /// [`Rule::may_clean`], with decisions 25 and 28 confirmed or not.
    pub fn may_clean_when(&self, decision_25: bool, decision_28: bool) -> bool {
        if !self.cleanup {
            return false;
        }
        if self.dev_cache {
            return decision_28;
        }
        decision_25 || self.id == "thumbnails"
    }
}

const BASE: Rule = Rule {
    id: "",
    title: "",
    app: "",
    patterns: &[],
    consequence: "",
    evidence: "",
    preselect: true,
    rebuilt: true,
    min_age_days: 0,
    only_files: &[],
    cleanup: false,
    dev_cache: false,
    close_first: &[],
    hold: "",
};

pub const RULES: &[Rule] = &[
    Rule {
        id: "user-temp",
        title: "Your temporary files",
        app: "Windows and your apps",
        patterns: &[r"%TEMP%"],
        consequence: "Short-lived working files apps left behind. Only files older than 7 days are counted; files an app is still using are skipped.",
        evidence: "This is your user TEMP folder, the location Windows gives every app for temporary files. Windows' own Disk Cleanup also removes files here that haven't changed for a week.",
        rebuilt: false,
        min_age_days: 7,
        cleanup: true,
        ..BASE
    },
    Rule {
        id: "windows-temp",
        title: "Windows temporary files",
        app: "Windows",
        patterns: &[r"%WINDIR%\Temp"],
        consequence: "Working files Windows and installers left behind. Only files older than 7 days are counted; files in use are skipped.",
        evidence: "This is the system TEMP folder inside the Windows folder.",
        rebuilt: false,
        min_age_days: 7,
        hold: ADMIN_ONLY,
        ..BASE
    },
    Rule {
        id: "update-downloads",
        title: "Windows Update downloads",
        app: "Windows Update",
        patterns: &[r"%WINDIR%\SoftwareDistribution\Download"],
        consequence: "Windows may download these again. Removing them does not uninstall any update. Only files older than 7 days are counted, so an update downloading now is left alone.",
        evidence: "Windows Update stores downloaded update packages in this folder.",
        min_age_days: 7,
        hold: ADMIN_ONLY,
        ..BASE
    },
    Rule {
        id: "inetcache",
        title: "Internet cache (legacy)",
        app: "Windows",
        patterns: &[r"%LOCALAPPDATA%\Microsoft\Windows\INetCache"],
        consequence: "Cached web content used by Windows components and older apps. It downloads again when needed.",
        evidence: "This is the Windows Internet cache (INetCache) in your profile.",
        cleanup: true,
        ..BASE
    },
    Rule {
        id: "thumbnails",
        title: "Thumbnail and icon cache",
        app: "File Explorer",
        patterns: &[r"%LOCALAPPDATA%\Microsoft\Windows\Explorer"],
        consequence: "File Explorer rebuilds thumbnails and icons as you browse. Folders full of photos or videos show previews a little slower the first time.",
        evidence: "Only the thumbcache_*.db and iconcache_*.db files in this folder are counted; nothing else in it is touched.",
        only_files: &["thumbcache_", "iconcache_"],
        cleanup: true,
        ..BASE
    },
    Rule {
        id: "crash-dumps",
        title: "App crash dumps",
        app: "Windows Error Reporting",
        patterns: &[r"%LOCALAPPDATA%\CrashDumps"],
        consequence: "Memory snapshots saved when apps crashed. Only useful if a developer asked you to send one.",
        evidence: "Windows Error Reporting writes per-user crash dumps to this folder.",
        preselect: false,
        rebuilt: false,
        cleanup: true,
        ..BASE
    },
    Rule {
        id: "error-reports",
        title: "Error reports",
        app: "Windows Error Reporting",
        patterns: &[
            r"%PROGRAMDATA%\Microsoft\Windows\WER\ReportArchive",
            r"%PROGRAMDATA%\Microsoft\Windows\WER\ReportQueue",
            r"%LOCALAPPDATA%\Microsoft\Windows\WER\ReportArchive",
            r"%LOCALAPPDATA%\Microsoft\Windows\WER\ReportQueue",
        ],
        consequence: "Problem reports that were sent or are waiting to be sent to Microsoft. Removing them only clears the history in Reliability Monitor.",
        evidence: "Windows Error Reporting archives and queues reports in these folders.",
        preselect: false,
        rebuilt: false,
        cleanup: true,
        ..BASE
    },
    Rule {
        id: "d3d-shaders",
        title: "DirectX shader cache",
        app: "DirectX",
        patterns: &[r"%LOCALAPPDATA%\D3DSCache"],
        consequence: "Games and apps rebuild shaders the next time they run. Expect slightly longer loading or brief stutter the first time.",
        evidence: "DirectX stores compiled shaders in D3DSCache.",
        cleanup: true,
        ..BASE
    },
    Rule {
        id: "nvidia-shaders",
        title: "NVIDIA shader cache",
        app: "NVIDIA graphics driver",
        patterns: &[
            r"%LOCALAPPDATA%\NVIDIA\DXCache",
            r"%LOCALAPPDATA%\NVIDIA\GLCache",
            r"%LOCALAPPDATA%\NVIDIA\OptixCache",
            r"%LOCALAPPDATA%\NVIDIA Corporation\NV_Cache",
        ],
        consequence: "Games rebuild these shaders the next time they run. Expect slightly longer loading or brief stutter the first time.",
        evidence: "The NVIDIA driver keeps compiled shaders in these folders.",
        cleanup: true,
        ..BASE
    },
    Rule {
        id: "amd-shaders",
        title: "AMD shader cache",
        app: "AMD graphics driver",
        patterns: &[
            r"%LOCALAPPDATA%\AMD\DxCache",
            r"%LOCALAPPDATA%\AMD\DxcCache",
            r"%LOCALAPPDATA%\AMD\GLCache",
            r"%LOCALAPPDATA%\AMD\VkCache",
        ],
        consequence: "Games rebuild these shaders the next time they run. Expect slightly longer loading or brief stutter the first time.",
        evidence: "The AMD driver keeps compiled shaders in these folders.",
        cleanup: true,
        ..BASE
    },
    Rule {
        id: "intel-shaders",
        title: "Intel shader cache",
        app: "Intel graphics driver",
        patterns: &[r"%LOCALAPPDATA%\Intel\ShaderCache"],
        consequence: "Apps and games rebuild these shaders the next time they run.",
        evidence: "The Intel graphics driver keeps compiled shaders in this folder.",
        cleanup: true,
        ..BASE
    },
    Rule {
        id: "steam-shaders",
        title: "Steam shader pre-caching",
        app: "Steam",
        patterns: &[r"%PROGRAMFILES(X86)%\Steam\steamapps\shadercache"],
        consequence: "Steam downloads or rebuilds shaders for each game when you next play it. Your games and saves are not affected.",
        evidence: "Steam stores per-game shader pre-caches in steamapps\\shadercache.",
        cleanup: true,
        close_first: &["steam.exe", "steamwebhelper.exe"],
        ..BASE
    },
    Rule {
        id: "steam-web",
        title: "Steam web cache",
        app: "Steam",
        patterns: &[r"%LOCALAPPDATA%\Steam\htmlcache", r"%PROGRAMFILES(X86)%\Steam\appcache\httpcache"],
        consequence: "Store pages and images load again from the internet. Mopper doesn't know whether Steam's built-in store pages will ask you to sign in again.",
        evidence: "Steam's built-in browser caches web content in these folders.",
        cleanup: true,
        close_first: &["steam.exe", "steamwebhelper.exe"],
        ..BASE
    },
    Rule {
        id: "firefox",
        title: "Firefox cache",
        app: "Mozilla Firefox",
        patterns: &[r"%LOCALAPPDATA%\Mozilla\Firefox\Profiles\*\cache2"],
        consequence: "Websites load their images and scripts again. Your bookmarks, passwords, history and logins are stored elsewhere and are not affected.",
        evidence: "Firefox keeps its disk cache in the cache2 folder of each profile under Local AppData.",
        cleanup: true,
        close_first: &["firefox.exe"],
        ..BASE
    },
    Rule {
        id: "opera",
        title: "Opera cache",
        app: "Opera",
        patterns: &[
            r"%LOCALAPPDATA%\Opera Software\Opera Stable\Cache",
            r"%LOCALAPPDATA%\Opera Software\Opera GX Stable\Cache",
        ],
        consequence: "Websites load their images and scripts again. Your bookmarks, passwords and logins are not affected.",
        evidence: "Opera keeps its disk cache in this folder under Local AppData.",
        cleanup: true,
        close_first: &["opera.exe"],
        ..BASE
    },
    Rule {
        id: "spotify",
        title: "Spotify offline cache",
        app: "Spotify",
        patterns: &[r"%LOCALAPPDATA%\Spotify\Data"],
        consequence: "Songs you played recently stream again from the internet. Downloaded playlists may need to download again.",
        evidence: "Spotify stores its streaming cache in this folder.",
        hold: "Mopper can't tell whether this folder also holds songs you downloaded for offline listening, so it doesn't clean it. Spotify can clear its own cache: Settings › Storage.",
        ..BASE
    },
    Rule {
        id: "store-app-caches",
        title: "Store app web caches",
        app: "Microsoft Store apps",
        patterns: &[r"%LOCALAPPDATA%\Packages\*\AC\INetCache", r"%LOCALAPPDATA%\Packages\*\TempState"],
        consequence: "Store apps download web content again and recreate temporary files when needed.",
        evidence: "Each Store app has its own INetCache and TempState folder inside its package folder.",
        cleanup: true,
        ..BASE
    },
    // Developer and package-manager caches (decision 28). Scoped strictly to
    // rebuildable cache subdirectories so credentials, config files and
    // installed binaries are never touched. Read-only while `DECISION_28` is
    // false; opt-in (`preselect: false`) once enabled.
    Rule {
        id: "npm-cache",
        title: "npm package cache",
        app: "npm",
        patterns: &[r"%LOCALAPPDATA%\npm-cache", r"%APPDATA%\npm-cache"],
        consequence: "npm downloads packages again when you next install them. Your projects, node_modules folders and npm settings are stored elsewhere and are not affected.",
        evidence: "npm stores downloaded package tarballs and HTTP cache files in npm-cache under AppData.",
        preselect: false,
        cleanup: true,
        dev_cache: true,
        close_first: &["node.exe"],
        hold: "Mopper only measures this location. Check the tool’s configured cache paths before clearing anything. Other projects may depend on these files for offline builds.",
        ..BASE
    },
    Rule {
        id: "pip-cache",
        title: "pip package cache",
        app: "pip",
        patterns: &[r"%LOCALAPPDATA%\pip\Cache"],
        consequence: "pip downloads Python packages again when you next install them. Your installed Python environments and pip configuration are not affected.",
        evidence: "pip stores downloaded wheels and HTTP responses in Local AppData\\pip\\Cache.",
        preselect: false,
        cleanup: true,
        dev_cache: true,
        close_first: &["python.exe"],
        hold: "Mopper only measures this location. Check the tool’s configured cache paths before clearing anything. Other projects may depend on these files for offline builds.",
        ..BASE
    },
    Rule {
        id: "cargo-cache",
        title: "Cargo crate cache",
        app: "Cargo",
        patterns: &[
            r"%USERPROFILE%\.cargo\registry\cache",
            r"%USERPROFILE%\.cargo\registry\src",
            r"%USERPROFILE%\.cargo\git\checkouts",
        ],
        consequence: "Cargo downloads and unpacks Rust crates again on the next build. Installed binaries in .cargo\\bin, configuration and credentials are outside these folders and are not touched.",
        evidence: "Cargo caches downloaded crates and git checkouts in .cargo\\registry\\cache, .cargo\\registry\\src and .cargo\\git\\checkouts.",
        preselect: false,
        cleanup: true,
        dev_cache: true,
        close_first: &["cargo.exe", "rustc.exe"],
        hold: "Mopper only measures this location. Check the tool’s configured cache paths before clearing anything. Other projects may depend on these files for offline builds.",
        ..BASE
    },
    Rule {
        id: "nuget-cache",
        title: "NuGet package cache",
        app: "NuGet",
        patterns: &[
            r"%USERPROFILE%\.nuget\packages",
            r"%LOCALAPPDATA%\NuGet\v3-cache",
        ],
        consequence: "NuGet downloads .NET packages again the next time you restore a project. Your projects, SDKs and NuGet configuration files are not affected.",
        evidence: "NuGet keeps its global package cache in .nuget\\packages and HTTP cache in Local AppData\\NuGet\\v3-cache.",
        preselect: false,
        cleanup: true,
        dev_cache: true,
        close_first: &["dotnet.exe", "msbuild.exe"],
        hold: "Mopper only measures this location. Check the tool’s configured cache paths before clearing anything. Other projects may depend on these files for offline builds.",
        ..BASE
    },
    Rule {
        id: "gradle-cache",
        title: "Gradle build cache",
        app: "Gradle",
        patterns: &[r"%USERPROFILE%\.gradle\caches"],
        consequence: "Gradle downloads dependencies and rebuilds cached build outputs on the next build. Your gradle.properties, init scripts and credentials in .gradle are outside this folder and are not touched.",
        evidence: "Gradle stores downloaded dependencies and build caches in .gradle\\caches.",
        preselect: false,
        cleanup: true,
        dev_cache: true,
        close_first: &["java.exe"],
        hold: "Mopper only measures this location. Check the tool’s configured cache paths before clearing anything. Other projects may depend on these files for offline builds.",
        ..BASE
    },
    Rule {
        id: "yarn-cache",
        title: "Yarn package cache",
        app: "Yarn",
        patterns: &[r"%LOCALAPPDATA%\Yarn\Cache"],
        consequence: "Yarn downloads JavaScript packages again when you next install them. Your projects and Yarn settings are stored elsewhere and are not affected.",
        evidence: "Yarn stores its global package cache in Local AppData\\Yarn\\Cache.",
        preselect: false,
        cleanup: true,
        dev_cache: true,
        close_first: &["node.exe"],
        hold: "Mopper only measures this location. Check the tool’s configured cache paths before clearing anything. Other projects may depend on these files for offline builds.",
        ..BASE
    },
    Rule {
        id: "pnpm-cache",
        title: "pnpm package cache",
        app: "pnpm",
        patterns: &[r"%LOCALAPPDATA%\pnpm-cache"],
        consequence: "pnpm downloads metadata and package cache files again when you next install packages. Your projects and pnpm store settings are stored elsewhere and are not affected.",
        evidence: "pnpm stores its metadata and download cache in Local AppData\\pnpm-cache.",
        preselect: false,
        cleanup: true,
        dev_cache: true,
        close_first: &["node.exe"],
        hold: "Mopper only measures this location. Check the tool’s configured cache paths before clearing anything. Other projects may depend on these files for offline builds.",
        ..BASE
    },
    Rule {
        id: "uv-cache",
        title: "uv package cache",
        app: "uv",
        patterns: &[r"%LOCALAPPDATA%\uv\cache"],
        consequence: "uv downloads Python packages and wheels again when you next install or sync an environment. Your virtual environments and uv configuration are stored elsewhere and are not affected.",
        evidence: "uv stores downloaded wheels and package archives in Local AppData\\uv\\cache.",
        preselect: false,
        cleanup: true,
        dev_cache: true,
        close_first: &["uv.exe", "python.exe"],
        hold: "Mopper only measures this location. Check the tool’s configured cache paths before clearing anything. Other projects may depend on these files for offline builds.",
        ..BASE
    },
    Rule {
        id: "playwright-browsers",
        title: "Playwright browser cache",
        app: "Playwright",
        patterns: &[r"%LOCALAPPDATA%\ms-playwright"],
        consequence: "Playwright downloads its test browsers again the next time you run npx playwright install. Your test suites and regular web browsers are not affected.",
        evidence: "Playwright downloads Chromium, Firefox and WebKit test binaries into Local AppData\\ms-playwright.",
        preselect: false,
        cleanup: true,
        dev_cache: true,
        close_first: &["node.exe", "python.exe"],
        hold: "Mopper only measures this location. Check the tool’s configured cache paths before clearing anything. Other projects may depend on these files for offline builds.",
        ..BASE
    },
    // The next three measure nothing themselves: they say what cleanup may do
    // with findings the scan makes elsewhere, so every cleanable finding
    // still comes from a rule whose `cleanup` switch is on.
    Rule {
        id: "chromium",
        title: "Chromium cache (known app)",
        app: "Chromium-based apps",
        consequence: "Caches a Chromium-based app Mopper knows by name rebuilds on its own.",
        evidence: "Found by `find_chromium_caches`; the app is in its list of known apps.",
        cleanup: true,
        ..BASE
    },
    Rule {
        id: "chromium-layout",
        title: "Chromium cache (unknown app)",
        app: "Chromium-based apps",
        consequence: "Folders laid out like Chromium's caches, in an app Mopper doesn't know by name.",
        evidence: "Found by `find_chromium_caches`; only the folder layout says what it is.",
        preselect: false,
        rebuilt: false,
        cleanup: true,
        ..BASE
    },
    Rule {
        id: "leftover",
        title: "App leftover",
        app: "Uninstalled apps",
        consequence: "A folder no installed app matched.",
        evidence: "Found by `leftovers::candidates`; no installed program, Store app or Start menu shortcut matched it.",
        preselect: false,
        rebuilt: false,
        cleanup: true,
        ..BASE
    },
];

pub fn by_id(id: &str) -> Option<&'static Rule> {
    RULES.iter().find(|r| r.id == id)
}

/// The one test for "does this rule cover this file", shared by the scan
/// (what Mopper measures) and cleanup (what Mopper deletes), so the two can
/// never disagree. `older_than` is a Unix time, 0 for no age limit. A file is
/// old enough only if it was both last changed and created before then:
/// unpacking an archive keeps the files' old change times, and an installer
/// running from a temporary folder must not look old because of that.
pub fn covers(only_files: &[&str], older_than: u64, name: &str, mtime: u64, ctime: u64) -> bool {
    // An unknown change time (0: unreadable or before 1970) is never taken as
    // "old enough". An unknown creation time (0) is: some Linux file systems
    // don't record one; Windows always does.
    if older_than != 0 && (mtime == 0 || mtime >= older_than || ctime >= older_than) {
        return false;
    }
    if only_files.is_empty() {
        return true;
    }
    let lower = name.to_lowercase();
    lower.ends_with(".db") && only_files.iter().any(|p| lower.starts_with(p))
}

/// Pure, synchronous path matcher against [`RULES`] without filesystem I/O.
///
/// Matches `%VAR%` prefixes and `*` wildcard components case-insensitively.
/// For whole-folder rules (`only_files` empty), matches both the rule's target
/// folder and any path inside it. For file-filtered rules (like `thumbnails`),
/// matches the target folder itself or a directly contained matching file.
pub fn match_path(path: &Path, dirs: &KnownDirs) -> Option<&'static Rule> {
    RULES.iter().find(|rule| {
        rule.patterns
            .iter()
            .any(|pattern| pattern_matches(path, pattern, rule.only_files, dirs))
    })
}

fn pattern_matches(path: &Path, pattern: &str, only_files: &[&str], dirs: &KnownDirs) -> bool {
    let mut parts = pattern.split('\\');
    let Some(first) = parts.next() else {
        return false;
    };
    let var = first.trim_matches('%');
    let Some(base) = dirs.expand(var) else {
        return false;
    };
    if !is_within(path, base) {
        return false;
    }
    let rel = rel_comps(path, base);
    let pat: Vec<&str> = parts.filter(|s| !s.is_empty()).collect();
    if rel.len() < pat.len() {
        return false;
    }
    for (p, r) in pat.iter().zip(rel.iter()) {
        if *p != "*" && !p.eq_ignore_ascii_case(r) {
            return false;
        }
    }
    if only_files.is_empty() || rel.len() == pat.len() {
        true
    } else if rel.len() == pat.len() + 1 {
        covers(only_files, 0, &rel[pat.len()], 0, 0)
    } else {
        false
    }
}

/// Expand a pattern to the folders that exist on this PC.
pub fn expand(pattern: &str, dirs: &KnownDirs) -> Vec<PathBuf> {
    let mut parts = pattern.split('\\');
    let Some(first) = parts.next() else {
        return vec![];
    };
    let var = first.trim_matches('%');
    let Some(base) = dirs.expand(var) else {
        return vec![];
    };
    let mut current = vec![base.to_path_buf()];
    for part in parts {
        let mut next = Vec::new();
        for c in &current {
            if part == "*" {
                let _ = list_dir(c, &mut |e| {
                    if e.is_dir && !e.is_link {
                        next.push(e.join_to(c));
                    }
                });
            } else {
                next.push(c.join(part));
            }
        }
        current = next;
    }
    current.retain(|p| p.is_dir());
    current
}

// ------------------------------------------------- Chromium / Electron --

/// Folder names Chromium-based apps use for caches they rebuild on their own.
pub const CHROMIUM_CACHE_DIRS: &[&str] = &[
    "Cache",
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "ShaderCache",
    "GrShaderCache",
    "GraphiteDawnCache",
];

pub struct ChromiumCache {
    pub app: String,
    /// The folder is where a browser or app Mopper knows keeps its data.
    /// Unknown apps are only recognised by layout, so they stay unverified.
    pub known: bool,
    pub dirs: Vec<PathBuf>,
}

const CHROMIUM_DIR_BUDGET: usize = 30_000;
const TOP_LEVEL_SKIP: &[&str] = &["packages", "temp", "programs", "crashdumps", "d3dscache"];

/// Find Chromium/Electron caches (Chrome, Edge, Brave, Discord, Slack, Teams,
/// VS Code…) by their folder layout rather than one rule per app.
///
/// A folder counts when it contains `GPUCache` and either `Cache` or
/// `Code Cache`: that combination is Chromium's own layout.
pub fn find_chromium_caches(dirs: &KnownDirs) -> Vec<ChromiumCache> {
    let cancel = AtomicBool::new(false);
    find_chromium_caches_cancellable(dirs, &cancel)
}

/// Like [`find_chromium_caches`], stopping cooperatively when `cancel` is set.
pub fn find_chromium_caches_cancellable(
    dirs: &KnownDirs,
    cancel: &AtomicBool,
) -> Vec<ChromiumCache> {
    find_chromium_caches_with_budget(dirs, CHROMIUM_DIR_BUDGET, cancel)
}

fn find_chromium_caches_with_budget(
    dirs: &KnownDirs,
    budget: usize,
    cancel: &AtomicBool,
) -> Vec<ChromiumCache> {
    if budget == 0 || cancel.load(Relaxed) {
        return Vec::new();
    }
    let roots: Vec<&Path> = [&dirs.local_appdata, &dirs.appdata]
        .into_iter()
        .flatten()
        .map(PathBuf::as_path)
        .collect();
    let per_root: Vec<Vec<ChromiumCache>> = if roots.len() > 1 {
        roots
            .into_par_iter()
            .map(|root| visit_root(root, budget, cancel))
            .collect()
    } else {
        roots
            .into_iter()
            .map(|root| visit_root(root, budget, cancel))
            .collect()
    };
    merge_caches(per_root.into_iter().flatten())
}

struct ChromiumScan<'a> {
    root: &'a Path,
    consumed: &'a AtomicUsize,
    budget: usize,
    cancel: &'a AtomicBool,
}

fn visit_root(root: &Path, budget: usize, cancel: &AtomicBool) -> Vec<ChromiumCache> {
    if budget == 0 || cancel.load(Relaxed) {
        return Vec::new();
    }
    crate::pace::obey();
    let mut subdirs = Vec::new();
    let _ = list_dir(root, &mut |e| {
        if e.is_dir && !e.is_link {
            subdirs.push(e.name_to_string());
        }
    });
    if cancel.load(Relaxed) {
        return Vec::new();
    }
    let consumed = AtomicUsize::new(subdirs.len());
    let mut out = Vec::new();
    let chromium_layout = detect_chromium_caches(root, root, &subdirs, &mut out);
    if chromium_layout || consumed.load(Relaxed) >= budget || cancel.load(Relaxed) {
        return out;
    }
    let children: Vec<PathBuf> = subdirs
        .into_iter()
        .filter(|s| {
            !TOP_LEVEL_SKIP.iter().any(|k| s.eq_ignore_ascii_case(k))
                && !CHROMIUM_CACHE_DIRS
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(s))
        })
        .map(|s| root.join(s))
        .collect();
    let scan = ChromiumScan {
        root,
        consumed: &consumed,
        budget,
        cancel,
    };
    let child_caches: Vec<Vec<ChromiumCache>> = children
        .into_par_iter()
        .map(|child| {
            let mut local = Vec::new();
            visit(&scan, &child, 1, &mut local);
            local
        })
        .collect();
    out.extend(child_caches.into_iter().flatten());
    out
}

fn push_cache(out: &mut Vec<ChromiumCache>, entry: ChromiumCache) {
    match out.iter_mut().find(|c| c.app == entry.app) {
        Some(c) => {
            c.known &= entry.known;
            c.dirs.extend(entry.dirs);
        }
        None => out.push(entry),
    }
}

fn merge_caches(entries: impl IntoIterator<Item = ChromiumCache>) -> Vec<ChromiumCache> {
    let mut found = Vec::new();
    for entry in entries {
        push_cache(&mut found, entry);
    }
    for c in &mut found {
        c.dirs.sort();
    }
    found.sort_by(|a, b| a.app.cmp(&b.app));
    found
}

fn detect_chromium_caches(
    root: &Path,
    dir: &Path,
    subdirs: &[String],
    out: &mut Vec<ChromiumCache>,
) -> bool {
    let has = |n: &str| subdirs.iter().any(|s| s.eq_ignore_ascii_case(n));
    let chromium_layout = has("GPUCache") && (has("Cache") || has("Code Cache"));
    // Chromium's per-install shader caches sit beside "Local State" in User Data.
    let user_data = dir
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("User Data"));
    if chromium_layout || user_data {
        let caches: Vec<PathBuf> = subdirs
            .iter()
            .filter(|s| {
                CHROMIUM_CACHE_DIRS
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(s))
            })
            .filter(|s| chromium_layout || !s.eq_ignore_ascii_case("Cache"))
            .map(|s| dir.join(s))
            .collect();
        if !caches.is_empty() {
            let (app, known) = app_name_for(root, dir);
            push_cache(
                out,
                ChromiumCache {
                    app,
                    known,
                    dirs: caches,
                },
            );
        }
    }
    chromium_layout
}

fn visit(scan: &ChromiumScan<'_>, dir: &Path, depth: u32, out: &mut Vec<ChromiumCache>) {
    if depth > 4 || scan.cancel.load(Relaxed) || scan.consumed.load(Relaxed) >= scan.budget {
        return;
    }
    crate::pace::obey();
    let mut subdirs = Vec::new();
    let _ = list_dir(dir, &mut |e| {
        if e.is_dir && !e.is_link {
            subdirs.push(e.name_to_string());
        }
    });
    if scan.cancel.load(Relaxed) {
        return;
    }
    let total = scan
        .consumed
        .fetch_add(subdirs.len(), Relaxed)
        .saturating_add(subdirs.len());
    let chromium_layout = detect_chromium_caches(scan.root, dir, &subdirs, out);
    if chromium_layout || depth >= 4 || total >= scan.budget || scan.cancel.load(Relaxed) {
        // Profiles never nest inside a profile, depth 4 is the deepest checked,
        // and there is no work to do once the root's directory budget is spent.
        return;
    }
    let is_microsoft = depth == 1
        && dir
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("Microsoft"));
    for s in subdirs {
        if scan.cancel.load(Relaxed) || scan.consumed.load(Relaxed) >= scan.budget {
            break;
        }
        let skip = (is_microsoft && s.eq_ignore_ascii_case("Windows"))
            || CHROMIUM_CACHE_DIRS
                .iter()
                .any(|c| c.eq_ignore_ascii_case(&s));
        if !skip {
            let child = dir.join(&s);
            visit(scan, &child, depth + 1, out);
        }
    }
}

/// Chromium-based apps Mopper knows by name: where their data sits under
/// AppData (first one or two folder names, lowercase), the name shown, and
/// the programs that must be closed before their caches are cleaned.
const KNOWN_CHROMIUM: &[(&str, &str, &[&str])] = &[
    ("google\\chrome", "Google Chrome", &["chrome.exe"]),
    ("google\\chrome beta", "Google Chrome Beta", &["chrome.exe"]),
    ("microsoft\\edge", "Microsoft Edge", &["msedge.exe"]),
    (
        "microsoft\\teams",
        "Microsoft Teams (classic)",
        &["teams.exe"],
    ),
    ("bravesoftware\\brave-browser", "Brave", &["brave.exe"]),
    ("vivaldi\\user data", "Vivaldi", &["vivaldi.exe"]),
    ("opera software\\opera stable", "Opera", &["opera.exe"]),
    (
        "opera software\\opera gx stable",
        "Opera GX",
        &["opera.exe"],
    ),
    ("code\\cache", "Visual Studio Code", &["code.exe"]),
    ("code", "Visual Studio Code", &["code.exe"]),
    ("discord", "Discord", &["discord.exe"]),
    ("slack", "Slack", &["slack.exe"]),
    ("spotify", "Spotify", &["spotify.exe"]),
    ("whatsapp", "WhatsApp", &["whatsapp.exe"]),
    ("obsidian", "Obsidian", &["obsidian.exe"]),
    ("notion", "Notion", &["notion.exe"]),
    ("figma", "Figma", &["figma.exe", "figma_agent.exe"]),
    ("zoom", "Zoom", &["zoom.exe"]),
];

/// Programs to close before cleaning a known Chromium app's caches.
pub fn chromium_exes(app: &str) -> &'static [&'static str] {
    KNOWN_CHROMIUM
        .iter()
        .find(|k| k.1 == app)
        .map_or(&[], |k| k.2)
}

/// Friendly app name from where the cache sits under AppData, and whether
/// it is one of the apps Mopper knows.
pub fn app_name_for(root: &Path, dir: &Path) -> (String, bool) {
    let rel: Vec<String> = dir
        .strip_prefix(root)
        .map(|r| {
            r.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    let key = rel
        .iter()
        .take(2)
        .map(|s| s.to_lowercase())
        .collect::<Vec<_>>()
        .join("\\");
    for (k, v, _) in KNOWN_CHROMIUM {
        if key == *k
            || key.starts_with(&format!("{k}\\"))
            || rel.first().is_some_and(|f| f.eq_ignore_ascii_case(k))
        {
            return (v.to_string(), true);
        }
    }
    let name = match rel.as_slice() {
        [] => "Unknown app".into(),
        [one, ..]
            if !["microsoft", "google", "programs"].contains(&one.to_lowercase().as_str()) =>
        {
            one.clone()
        }
        [_, two, ..] => two.clone(),
        [one] => one.clone(),
    };
    (name, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn expands_wildcards_and_detects_chromium() {
        let base = std::env::temp_dir().join(format!("mopper-rules-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        for p in [
            "Mozilla/Firefox/Profiles/abc.default/cache2",
            "Mozilla/Firefox/Profiles/xyz.dev/cache2",
            "Google/Chrome/User Data/Default/Cache",
            "Google/Chrome/User Data/Default/GPUCache",
            "Google/Chrome/User Data/Profile 1/Code Cache",
            "Google/Chrome/User Data/Profile 1/GPUCache",
            "Google/Chrome/User Data/ShaderCache",
        ] {
            fs::create_dir_all(local.join(p)).unwrap();
        }
        let roaming = base.join("Roaming");
        fs::create_dir_all(roaming.join("discord/Cache")).unwrap();
        fs::create_dir_all(roaming.join("discord/GPUCache")).unwrap();
        fs::create_dir_all(roaming.join("NotAnApp/Cache")).unwrap();

        let dirs = KnownDirs {
            local_appdata: Some(local),
            appdata: Some(roaming),
            ..Default::default()
        };
        assert_eq!(
            expand(r"%LOCALAPPDATA%\Mozilla\Firefox\Profiles\*\cache2", &dirs).len(),
            2
        );
        assert!(expand(r"%WINDIR%\Temp", &dirs).is_empty());

        let mut found = find_chromium_caches(&dirs);
        found.sort_by(|a, b| a.app.cmp(&b.app));
        let names: Vec<_> = found.iter().map(|c| c.app.as_str()).collect();
        assert_eq!(names, ["Discord", "Google Chrome"]);
        assert_eq!(found[1].dirs.len(), 5, "{:?}", found[1].dirs);
        assert!(found.iter().all(|c| c.known));
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn thumbnail_rule_covers_only_cache_databases() {
        let r = by_id("thumbnails").unwrap();
        assert!(r.cleanup);
        let yes = ["thumbcache_32.db", "THUMBCACHE_IDX.DB", "iconcache_16.db"];
        let no = [
            "thumbcache_32.db.bak",
            "notes.db",
            "ExplorerStartupLog.etl",
            "iconcache.txt",
            "my thumbcache_1.db",
        ];
        for n in yes {
            assert!(covers(r.only_files, 0, n, 0, 0), "{n}");
        }
        for n in no {
            assert!(!covers(r.only_files, 0, n, 0, 0), "{n}");
        }
        // Without decision 25 or 28, only decision 24's rule.
        let without: Vec<&str> = RULES
            .iter()
            .filter(|r| r.may_clean_when(false, false))
            .map(|r| r.id)
            .collect();
        assert_eq!(without, vec!["thumbnails"]);
        // What decision 25 cleans is exactly what it lists, without developer
        // caches until decision 28 is also enabled.
        let mut cleanable_25: Vec<&str> = RULES
            .iter()
            .filter(|r| r.may_clean_when(true, false))
            .map(|r| r.id)
            .collect();
        cleanable_25.sort();
        let mut agreed_25 = vec![
            "user-temp",
            "inetcache",
            "thumbnails",
            "crash-dumps",
            "error-reports",
            "d3d-shaders",
            "nvidia-shaders",
            "amd-shaders",
            "intel-shaders",
            "steam-shaders",
            "steam-web",
            "firefox",
            "opera",
            "store-app-caches",
            "chromium",
            "chromium-layout",
            "leftover",
        ];
        agreed_25.sort();
        assert_eq!(cleanable_25, agreed_25);
        // Decision 28 gates all 9 developer cache rules; none are preselected,
        // all are rebuilt (DeleteNow), and all have close_first executables.
        let mut dev_ids: Vec<&str> = RULES.iter().filter(|r| r.dev_cache).map(|r| r.id).collect();
        dev_ids.sort();
        let mut expected_dev = vec![
            "npm-cache",
            "pip-cache",
            "cargo-cache",
            "nuget-cache",
            "gradle-cache",
            "yarn-cache",
            "pnpm-cache",
            "uv-cache",
            "playwright-browsers",
        ];
        expected_dev.sort();
        assert_eq!(dev_ids, expected_dev);
        for r in RULES.iter().filter(|r| r.dev_cache) {
            assert!(
                !r.may_clean_when(true, false),
                "{} must stay off when DECISION_28 is false",
                r.id
            );
            assert!(
                r.may_clean_when(true, true),
                "{} must be cleanable when DECISION_28 is true",
                r.id
            );
            assert!(!r.preselect, "{} must be opt-in (preselect: false)", r.id);
            assert!(r.rebuilt, "{} must be rebuilt (DeleteNow)", r.id);
            assert!(
                !r.close_first.is_empty(),
                "{} must declare close_first executables",
                r.id
            );
            assert!(
                r.hold.contains("only measures"),
                "{} must explain why it is held",
                r.id
            );
        }
        let mut with_28: Vec<&str> = RULES
            .iter()
            .filter(|r| r.may_clean_when(true, true))
            .map(|r| r.id)
            .collect();
        with_28.sort();
        let mut expected_all = agreed_25.clone();
        expected_all.extend(expected_dev);
        expected_all.sort();
        assert_eq!(with_28, expected_all);
        let mut shipped: Vec<&str> = RULES
            .iter()
            .filter(|r| r.may_clean_when(DECISION_25, DECISION_28))
            .map(|r| r.id)
            .collect();
        shipped.sort();
        assert_eq!(
            shipped,
            match (DECISION_25, DECISION_28) {
                (true, true) => expected_all,
                (true, false) => agreed_25,
                (false, false) => vec!["thumbnails"],
                (false, true) => unreachable!(),
            }
        );
        // Every rule Mopper doesn't clean says why.
        for r in RULES
            .iter()
            .filter(|r| !r.may_clean_when(DECISION_25, DECISION_28))
        {
            assert!(
                !r.hold.is_empty(),
                "{} has no reason for not cleaning",
                r.id
            );
        }
        let ids: std::collections::HashSet<_> = RULES.iter().map(|r| r.id).collect();
        assert_eq!(ids.len(), RULES.len(), "rule ids are unique");
        assert!(!ids.contains(""));
    }

    #[test]
    fn expands_all_developer_cache_patterns_without_touching_siblings() {
        let base = std::env::temp_dir().join(format!("mopper-dev-expand-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        let roaming = base.join("Roaming");
        let profile = base.join("Profile");
        for p in [
            local.join("npm-cache"),
            roaming.join("npm-cache"),
            local.join("pip/Cache"),
            profile.join(".cargo/registry/cache"),
            profile.join(".cargo/registry/src"),
            profile.join(".cargo/git/checkouts"),
            profile.join(".cargo/bin"),
            profile.join(".nuget/packages"),
            local.join("NuGet/v3-cache"),
            profile.join(".gradle/caches"),
            profile.join(".gradle/init.d"),
            local.join("Yarn/Cache"),
            local.join("pnpm-cache"),
            local.join("uv/cache"),
            local.join("ms-playwright"),
        ] {
            fs::create_dir_all(p).unwrap();
        }
        let dirs = KnownDirs {
            local_appdata: Some(local.clone()),
            appdata: Some(roaming.clone()),
            userprofile: Some(profile.clone()),
            ..Default::default()
        };
        let expected_counts = [
            ("npm-cache", 2),
            ("pip-cache", 1),
            ("cargo-cache", 3),
            ("nuget-cache", 2),
            ("gradle-cache", 1),
            ("yarn-cache", 1),
            ("pnpm-cache", 1),
            ("uv-cache", 1),
            ("playwright-browsers", 1),
        ];
        for (id, count) in expected_counts {
            let r = by_id(id).unwrap();
            let expanded: Vec<PathBuf> = r.patterns.iter().flat_map(|p| expand(p, &dirs)).collect();
            assert_eq!(expanded.len(), count, "{id} expanded to {expanded:?}");
            assert!(!expanded.contains(&profile.join(".cargo/bin")));
            assert!(!expanded.contains(&profile.join(".gradle/init.d")));
        }
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn an_unknown_timestamp_is_never_old_enough() {
        // 0 is what an unreadable or pre-1970 timestamp becomes.
        assert!(
            !covers(&[], 1000, "a.tmp", 0, 0),
            "a file with no known age passed a 7-day limit"
        );
        assert!(covers(&[], 0, "a.tmp", 0, 0), "no age limit: still counted");
    }

    #[test]
    fn skips_microsoft_windows_when_looking_for_chromium_caches() {
        let base = std::env::temp_dir().join(format!("mopper-skip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let app = base.join("Microsoft").join("Windows").join("SomeApp");
        for d in ["GPUCache", "Cache"] {
            fs::create_dir_all(app.join(d)).unwrap();
        }
        // Edge lives under Microsoft too and must still be found.
        for d in ["GPUCache", "Cache"] {
            fs::create_dir_all(
                base.join("Microsoft")
                    .join("Edge")
                    .join("User Data")
                    .join("Default")
                    .join(d),
            )
            .unwrap();
        }
        let dirs = KnownDirs {
            local_appdata: Some(base.clone()),
            ..Default::default()
        };
        let found: Vec<_> = find_chromium_caches(&dirs)
            .into_iter()
            .map(|c| (c.app, c.dirs.len()))
            .collect();
        eprintln!("SKIP LIST: found {found:?}");
        fs::remove_dir_all(&base).unwrap();
        assert!(
            found.iter().all(|(app, _)| app != "Windows"),
            "searched inside Microsoft\\Windows: {found:?}"
        );
        assert!(
            found.iter().any(|(app, _)| app == "Microsoft Edge"),
            "{found:?}"
        );
    }

    #[test]
    fn no_rule_promises_you_stay_signed_in() {
        // Decision 24: Mopper can't check sign-ins, so it doesn't promise them.
        for r in RULES {
            assert!(
                !r.consequence.contains("You stay signed in"),
                "{}: {}",
                r.id,
                r.consequence
            );
        }
    }

    #[test]
    fn age_limit_skips_new_files() {
        assert!(covers(&[], 1000, "a.tmp", 999, 0));
        assert!(!covers(&[], 1000, "a.tmp", 1000, 0));
        assert!(covers(&[], 0, "a.tmp", u64::MAX, u64::MAX));
        // Old change time, but created recently (unpacked from an archive).
        assert!(
            !covers(&[], 1000, "a.tmp", 999, 1000),
            "a newly created file passed the age limit"
        );
        assert!(covers(&[], 1000, "a.tmp", 999, 999));
    }

    #[test]
    fn matches_paths_statically_without_disk_io() {
        let dirs = KnownDirs {
            local_appdata: Some(r"C:\Users\a\AppData\Local".into()),
            temp: Some(r"C:\Users\a\AppData\Local\Temp".into()),
            windir: Some(r"C:\Windows".into()),
            programdata: Some(r"C:\ProgramData".into()),
            program_files_x86: Some(r"C:\Program Files (x86)".into()),
            ..Default::default()
        };
        let id = |p: &str| match_path(Path::new(p), &dirs).map(|r| r.id);
        assert_eq!(id(r"C:\Users\a\AppData\Local\Temp"), Some("user-temp"));
        assert_eq!(
            id(r"c:/users/a/appdata/local/temp/nested"),
            Some("user-temp")
        );
        assert_eq!(id(r"C:\Windows\Temp"), Some("windows-temp"));
        assert_eq!(
            id(r"C:\Windows\SoftwareDistribution\Download"),
            Some("update-downloads")
        );
        assert_eq!(
            id(r"C:\Users\a\AppData\Local\D3DSCache"),
            Some("d3d-shaders")
        );
        assert_eq!(
            id(r"C:\Users\a\AppData\Local\CrashDumps"),
            Some("crash-dumps")
        );
        assert_eq!(
            id(r"C:\Users\a\AppData\Local\NVIDIA\DXCache"),
            Some("nvidia-shaders")
        );
        assert_eq!(
            id(r"C:\Users\a\AppData\Local\Mozilla\Firefox\Profiles\abc.default\cache2"),
            Some("firefox")
        );
        assert_eq!(
            id(r"C:\Users\a\AppData\Local\Packages\MyApp_123\AC\INetCache"),
            Some("store-app-caches")
        );
        assert_eq!(
            id(r"C:\Program Files (x86)\Steam\steamapps\shadercache"),
            Some("steam-shaders")
        );
        // File-filtered rule matches the Explorer folder and thumbcache_*.db, not unrelated subfolders.
        assert_eq!(
            id(r"C:\Users\a\AppData\Local\Microsoft\Windows\Explorer"),
            Some("thumbnails")
        );
        assert_eq!(
            id(r"C:\Users\a\AppData\Local\Microsoft\Windows\Explorer\thumbcache_96.db"),
            Some("thumbnails")
        );
        assert_eq!(
            id(r"C:\Users\a\AppData\Local\Microsoft\Windows\Explorer\Subfolder"),
            None
        );
        // Non-matches
        assert_eq!(id(r"C:\Users\a\AppData\Local\NVIDIA"), None);
        assert_eq!(id(r"C:\Users\a\AppData\Local\Programs"), None);
        assert_eq!(id(r"C:\Users\a\AppData\Local\OldThing"), None);
    }

    #[test]
    fn chromium_skip_rules_apply_only_at_expected_depths() {
        let base = std::env::temp_dir().join(format!("mopper-skip-depth-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        // Single-segment skip names at depth 0 must be skipped (case-insensitively).
        for top in ["Packages", "TEMP", "programs", "CrashDumps", "D3DSCache"] {
            for d in ["GPUCache", "Cache"] {
                fs::create_dir_all(base.join(top).join("HiddenApp").join(d)).unwrap();
            }
        }
        // Same names nested deeper (depth 1) must NOT be skipped.
        for d in ["GPUCache", "Cache"] {
            fs::create_dir_all(base.join("MyApp").join("Temp").join(d)).unwrap();
            fs::create_dir_all(base.join("OtherVendor").join("Windows").join(d)).unwrap();
        }
        // Microsoft\Windows at depth 1 must be skipped, case-insensitively.
        for d in ["GPUCache", "Cache"] {
            fs::create_dir_all(
                base.join("MICROSOFT")
                    .join("windows")
                    .join("Skipped")
                    .join(d),
            )
            .unwrap();
        }
        let dirs = KnownDirs {
            local_appdata: Some(base.clone()),
            ..Default::default()
        };
        let found = find_chromium_caches(&dirs);
        fs::remove_dir_all(&base).unwrap();
        let apps: Vec<&str> = found.iter().map(|c| c.app.as_str()).collect();
        assert_eq!(apps, vec!["MyApp", "OtherVendor"]);
    }

    #[test]
    fn chromium_discovery_stops_at_depth_four() {
        let base = std::env::temp_dir().join(format!("mopper-depth4-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        // Depth 4: base (0) / A (1) / B (2) / C (3) / D (4) -> should be found.
        for d in ["GPUCache", "Cache"] {
            fs::create_dir_all(base.join("DepthFourApp/B/C/D").join(d)).unwrap();
        }
        // Depth 5: base (0) / A (1) / B (2) / C (3) / D (4) / E (5) -> must NOT be found.
        for d in ["GPUCache", "Cache"] {
            fs::create_dir_all(base.join("DepthFiveApp/B/C/D/E").join(d)).unwrap();
        }
        let dirs = KnownDirs {
            local_appdata: Some(base.clone()),
            ..Default::default()
        };
        let found = find_chromium_caches(&dirs);
        fs::remove_dir_all(&base).unwrap();
        let apps: Vec<&str> = found.iter().map(|c| c.app.as_str()).collect();
        assert_eq!(apps, vec!["DepthFourApp"]);
    }

    #[test]
    fn chromium_discovery_respects_directory_budget() {
        let base = std::env::temp_dir().join(format!("mopper-budget-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for i in 0..40 {
            let app = base.join(format!("App{i:02}"));
            for filler in 0..4 {
                fs::create_dir_all(app.join(format!("Filler{filler}"))).unwrap();
            }
            for d in ["GPUCache", "Cache"] {
                fs::create_dir_all(app.join("Sub").join(d)).unwrap();
            }
        }
        let dirs = KnownDirs {
            local_appdata: Some(base.clone()),
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        // With budget = 0, nothing is listed or found.
        assert!(find_chromium_caches_with_budget(&dirs, 0, &cancel).is_empty());
        // Root itself lists 40 subdirs, immediately exhausting a budget of 5.
        let found_zero = find_chromium_caches_with_budget(&dirs, 5, &cancel);
        assert!(
            found_zero.is_empty(),
            "expected budget stop at root, got {} apps",
            found_zero.len()
        );
        // Mid-tree budget: root consumes 40, leaving 10 for this root, so it stops well before all 40 apps.
        let found_partial = find_chromium_caches_with_budget(&dirs, 50, &cancel);
        assert!(
            found_partial.len() < 40,
            "expected mid-tree budget stop, got all {} apps",
            found_partial.len()
        );
        // Parallel workers share the root budget atomically, so mid-tree truncation
        // subsets may vary by thread schedule while staying bounded and sorted.
        for _ in 0..20 {
            let partial = find_chromium_caches_with_budget(&dirs, 100, &cancel);
            assert!(
                !partial.is_empty() && partial.len() < 40,
                "expected bounded partial stop, got {} apps",
                partial.len()
            );
            assert!(
                partial.windows(2).all(|w| w[0].app < w[1].app),
                "apps not sorted: {:?}",
                partial.iter().map(|c| &c.app).collect::<Vec<_>>()
            );
            for c in &partial {
                assert!(
                    c.dirs.windows(2).all(|w| w[0] <= w[1]),
                    "dirs not sorted for {}: {:?}",
                    c.app,
                    c.dirs
                );
            }
        }
        // With a generous budget, all 40 apps are found deterministically.
        let found_all = find_chromium_caches_with_budget(&dirs, 10_000, &cancel);
        fs::remove_dir_all(&base).unwrap();
        assert_eq!(found_all.len(), 40);
        assert!(found_all.windows(2).all(|w| w[0].app < w[1].app));
    }

    #[test]
    fn chromium_discovery_aborts_when_cancelled_and_sorts_full_traversal() {
        let base = std::env::temp_dir().join(format!("mopper-cancel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for i in 0..25 {
            let app = base.join(format!("App{i:02}"));
            for d in ["GPUCache", "Cache", "Code Cache"] {
                fs::create_dir_all(app.join(d)).unwrap();
            }
        }
        let dirs = KnownDirs {
            local_appdata: Some(base.clone()),
            ..Default::default()
        };

        // Pre-set cancel returns immediately without listing directories.
        let cancelled = AtomicBool::new(true);
        let started = std::time::Instant::now();
        let aborted = find_chromium_caches_cancellable(&dirs, &cancelled);
        let elapsed = started.elapsed();
        assert!(
            aborted.is_empty(),
            "cancelled discovery returned {} apps",
            aborted.len()
        );
        assert!(
            elapsed < std::time::Duration::from_millis(200),
            "cancelled discovery took too long: {elapsed:?}"
        );

        // Full uncancelled traversal returns deterministic, sorted output across runs.
        let running = AtomicBool::new(false);
        let first: Vec<(String, Vec<PathBuf>)> = find_chromium_caches_cancellable(&dirs, &running)
            .into_iter()
            .map(|c| (c.app, c.dirs))
            .collect();
        let second: Vec<(String, Vec<PathBuf>)> = find_chromium_caches_cancellable(&dirs, &running)
            .into_iter()
            .map(|c| (c.app, c.dirs))
            .collect();
        fs::remove_dir_all(&base).unwrap();

        assert_eq!(first.len(), 25);
        assert!(first.windows(2).all(|w| w[0].0 < w[1].0));
        for (app, cache_dirs) in &first {
            assert!(
                cache_dirs.windows(2).all(|w| w[0] <= w[1]),
                "dirs not sorted for {app}: {cache_dirs:?}"
            );
        }
        assert_eq!(first, second);
    }

    #[test]
    fn chromium_discovery_merges_and_sorts_deterministically() {
        let base = std::env::temp_dir().join(format!("mopper-merge-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let local = base.join("Local");
        let roaming = base.join("Roaming");
        // Same app ("Discord") split across both roots, plus multiple profiles for Chrome.
        for p in [
            "Google/Chrome/User Data/Profile 2/Cache",
            "Google/Chrome/User Data/Profile 2/GPUCache",
            "Google/Chrome/User Data/Default/Cache",
            "Google/Chrome/User Data/Default/GPUCache",
            "Discord/Cache",
            "Discord/GPUCache",
            "ZetaApp/Cache",
            "ZetaApp/GPUCache",
            "AlphaApp/Cache",
            "AlphaApp/GPUCache",
        ] {
            fs::create_dir_all(local.join(p)).unwrap();
        }
        for p in ["Discord/Code Cache", "Discord/GPUCache"] {
            fs::create_dir_all(roaming.join(p)).unwrap();
        }
        let dirs = KnownDirs {
            local_appdata: Some(local),
            appdata: Some(roaming),
            ..Default::default()
        };
        let first = find_chromium_caches(&dirs);
        let second = find_chromium_caches(&dirs);
        fs::remove_dir_all(&base).unwrap();

        let names: Vec<&str> = first.iter().map(|c| c.app.as_str()).collect();
        assert_eq!(
            names,
            vec!["AlphaApp", "Discord", "Google Chrome", "ZetaApp"]
        );
        let discord = first.iter().find(|c| c.app == "Discord").unwrap();
        assert!(discord.known);
        assert_eq!(discord.dirs.len(), 4);
        assert!(
            discord.dirs.windows(2).all(|w| w[0] <= w[1]),
            "dirs not sorted: {:?}",
            discord.dirs
        );
        assert_eq!(
            first
                .iter()
                .map(|c| (&c.app, c.known, &c.dirs))
                .collect::<Vec<_>>(),
            second
                .iter()
                .map(|c| (&c.app, c.known, &c.dirs))
                .collect::<Vec<_>>(),
        );
    }
}
