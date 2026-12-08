//! Catalog of known disposable locations (decision 11A: rebuildable caches and
//! temporary files). Every entry carries the consequence and evidence text the
//! inspector shows, so the explanation is reviewed together with the rule.

use crate::platform::KnownDirs;
use crate::walk::list_dir;
use std::path::{Path, PathBuf};

pub struct Rule {
    /// Stable id, used by cleanup and in tests. Never shown.
    pub id: &'static str,
    pub title: &'static str,
    pub app: &'static str,
    /// `%VAR%\a\b`; a `*` component matches every subfolder.
    pub patterns: &'static [&'static str],
    pub consequence: &'static str,
    pub evidence: &'static str,
    /// Ticked by default. False for verified items someone may still want.
    pub preselect: bool,
    /// The app or Windows recreates this data on its own.
    pub rebuilt: bool,
    /// Count only files older than this many days (0 = all).
    pub min_age_days: u32,
    /// When set, count only files directly in the folder whose lowercase
    /// name starts with one of these prefixes; nothing else is touched.
    pub only_files: &'static [&'static str],
    /// This build may delete what the rule measures (decision 24). The
    /// per-rule switch: only reviewed rules with a fixture test turn it on.
    pub cleanup: bool,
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
};

pub const RULES: &[Rule] = &[
    Rule {
        id: "user-temp",
        title: "Your temporary files",
        app: "Windows and your apps",
        patterns: &[r"%TEMP%"],
        consequence: "Short-lived working files apps left behind. Only files older than 7 days are counted; files an app is still using are skipped.",
        evidence: "This is your user TEMP folder, the location Windows gives every app for temporary files.",
        rebuilt: false,
        min_age_days: 7,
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
        ..BASE
    },
    Rule {
        id: "inetcache",
        title: "Internet cache (legacy)",
        app: "Windows",
        patterns: &[r"%LOCALAPPDATA%\Microsoft\Windows\INetCache"],
        consequence: "Cached web content used by Windows components and older apps. It downloads again when needed.",
        evidence: "This is the Windows Internet cache (INetCache) in your profile.",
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
        ..BASE
    },
    Rule {
        id: "d3d-shaders",
        title: "DirectX shader cache",
        app: "DirectX",
        patterns: &[r"%LOCALAPPDATA%\D3DSCache"],
        consequence: "Games and apps rebuild shaders the next time they run. Expect slightly longer loading or brief stutter the first time.",
        evidence: "DirectX stores compiled shaders in D3DSCache.",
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
        ..BASE
    },
    Rule {
        id: "intel-shaders",
        title: "Intel shader cache",
        app: "Intel graphics driver",
        patterns: &[r"%LOCALAPPDATA%\Intel\ShaderCache"],
        consequence: "Apps and games rebuild these shaders the next time they run.",
        evidence: "The Intel graphics driver keeps compiled shaders in this folder.",
        ..BASE
    },
    Rule {
        id: "steam-shaders",
        title: "Steam shader pre-caching",
        app: "Steam",
        patterns: &[r"%PROGRAMFILES(X86)%\Steam\steamapps\shadercache"],
        consequence: "Steam downloads or rebuilds shaders for each game when you next play it. Your games and saves are not affected.",
        evidence: "Steam stores per-game shader pre-caches in steamapps\\shadercache.",
        ..BASE
    },
    Rule {
        id: "steam-web",
        title: "Steam web cache",
        app: "Steam",
        patterns: &[r"%LOCALAPPDATA%\Steam\htmlcache", r"%PROGRAMFILES(X86)%\Steam\appcache\httpcache"],
        consequence: "Store pages and images load again from the internet. Mopper doesn't know whether Steam's built-in store pages will ask you to sign in again.",
        evidence: "Steam's built-in browser caches web content in these folders.",
        ..BASE
    },
    Rule {
        id: "firefox",
        title: "Firefox cache",
        app: "Mozilla Firefox",
        patterns: &[r"%LOCALAPPDATA%\Mozilla\Firefox\Profiles\*\cache2"],
        consequence: "Websites load their images and scripts again. Your bookmarks, passwords, history and logins are stored elsewhere and are not affected.",
        evidence: "Firefox keeps its disk cache in the cache2 folder of each profile under Local AppData.",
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
        ..BASE
    },
    Rule {
        id: "spotify",
        title: "Spotify offline cache",
        app: "Spotify",
        patterns: &[r"%LOCALAPPDATA%\Spotify\Data"],
        consequence: "Songs you played recently stream again from the internet. Downloaded playlists may need to download again.",
        evidence: "Spotify stores its streaming cache in this folder.",
        ..BASE
    },
    Rule {
        id: "store-app-caches",
        title: "Store app web caches",
        app: "Microsoft Store apps",
        patterns: &[r"%LOCALAPPDATA%\Packages\*\AC\INetCache", r"%LOCALAPPDATA%\Packages\*\TempState"],
        consequence: "Store apps download web content again and recreate temporary files when needed.",
        evidence: "Each Store app has its own INetCache and TempState folder inside its package folder.",
        ..BASE
    },
];

pub fn by_id(id: &str) -> Option<&'static Rule> {
    RULES.iter().find(|r| r.id == id)
}

/// The one test for "does this rule cover this file", shared by the scan
/// (what Mopper measures) and cleanup (what Mopper deletes), so the two can
/// never disagree. `older_than` is a Unix time, 0 for no age limit.
pub fn covers(only_files: &[&str], older_than: u64, name: &str, mtime: u64) -> bool {
    // An unknown timestamp (0: unreadable or before 1970) is never taken as
    // "old enough".
    if older_than != 0 && (mtime == 0 || mtime >= older_than) {
        return false;
    }
    if only_files.is_empty() {
        return true;
    }
    let lower = name.to_lowercase();
    lower.ends_with(".db") && only_files.iter().any(|p| lower.starts_with(p))
}

/// Expand a pattern to the folders that exist on this PC.
pub fn expand(pattern: &str, dirs: &KnownDirs) -> Vec<PathBuf> {
    let mut parts = pattern.split('\\');
    let Some(first) = parts.next() else { return vec![] };
    let var = first.trim_matches('%');
    let Some(base) = dirs.expand(var) else { return vec![] };
    let mut current = vec![base.to_path_buf()];
    for part in parts {
        let mut next = Vec::new();
        for c in &current {
            if part == "*" {
                let _ = list_dir(c, &mut |e| {
                    if e.is_dir && !e.is_link {
                        next.push(c.join(&e.name));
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

/// Find Chromium/Electron caches (Chrome, Edge, Brave, Discord, Slack, Teams,
/// VS Code…) by their folder layout rather than one rule per app.
///
/// A folder counts when it contains `GPUCache` and either `Cache` or
/// `Code Cache`: that combination is Chromium's own layout.
pub fn find_chromium_caches(dirs: &KnownDirs) -> Vec<ChromiumCache> {
    let mut found: Vec<ChromiumCache> = Vec::new();
    for root in [&dirs.local_appdata, &dirs.appdata].into_iter().flatten() {
        let mut budget = 30_000usize;
        visit(root, root, 0, &mut budget, &mut found);
    }
    found
}

fn visit(root: &Path, dir: &Path, depth: u32, budget: &mut usize, out: &mut Vec<ChromiumCache>) {
    if depth > 4 || *budget == 0 {
        return;
    }
    let mut subdirs = Vec::new();
    let _ = list_dir(dir, &mut |e| {
        if e.is_dir && !e.is_link {
            subdirs.push(e.name);
        }
    });
    *budget = budget.saturating_sub(subdirs.len());
    let has = |n: &str| subdirs.iter().any(|s| s.eq_ignore_ascii_case(n));
    let chromium_layout = has("GPUCache") && (has("Cache") || has("Code Cache"));
    // Chromium's per-install shader caches sit beside "Local State" in User Data.
    let user_data = dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("User Data"));
    if chromium_layout || user_data {
        let caches: Vec<PathBuf> = subdirs
            .iter()
            .filter(|s| CHROMIUM_CACHE_DIRS.iter().any(|c| c.eq_ignore_ascii_case(s)))
            .filter(|s| chromium_layout || !s.eq_ignore_ascii_case("Cache"))
            .map(|s| dir.join(s))
            .collect();
        if !caches.is_empty() {
            let (app, known) = app_name_for(root, dir);
            match out.iter_mut().find(|c| c.app == app) {
                Some(c) => c.dirs.extend(caches),
                None => out.push(ChromiumCache { app, known, dirs: caches }),
            }
        }
    }
    if chromium_layout {
        // Profiles never nest inside a profile; no need to go deeper.
        return;
    }
    for s in subdirs {
        // Compared with the path below the AppData root, so the two-part
        // "microsoft\\windows" entry can match (a single name never could).
        let child = crate::platform::norm(&dir.join(&s));
        let rel = child.strip_prefix(&crate::platform::norm(root)).unwrap_or(&child).trim_start_matches('\\');
        let skip = ["packages", "temp", "microsoft\\windows", "programs", "crashdumps", "d3dscache"].contains(&rel);
        let skip = skip || CHROMIUM_CACHE_DIRS.iter().any(|c| c.eq_ignore_ascii_case(&s));
        if !skip {
            visit(root, &dir.join(&s), depth + 1, budget, out);
        }
    }
}

/// Friendly app name from where the cache sits under AppData, and whether
/// it is one of the apps Mopper knows.
pub fn app_name_for(root: &Path, dir: &Path) -> (String, bool) {
    let rel: Vec<String> = dir
        .strip_prefix(root)
        .map(|r| r.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    let key = rel.iter().take(2).map(|s| s.to_lowercase()).collect::<Vec<_>>().join("\\");
    const KNOWN: &[(&str, &str)] = &[
        ("google\\chrome", "Google Chrome"),
        ("google\\chrome beta", "Google Chrome Beta"),
        ("microsoft\\edge", "Microsoft Edge"),
        ("microsoft\\teams", "Microsoft Teams (classic)"),
        ("bravesoftware\\brave-browser", "Brave"),
        ("vivaldi\\user data", "Vivaldi"),
        ("code\\cache", "Visual Studio Code"),
        ("code", "Visual Studio Code"),
        ("discord", "Discord"),
        ("slack", "Slack"),
        ("spotify", "Spotify"),
        ("whatsapp", "WhatsApp"),
        ("obsidian", "Obsidian"),
        ("notion", "Notion"),
        ("figma", "Figma"),
        ("zoom", "Zoom"),
    ];
    for (k, v) in KNOWN {
        if key == *k || key.starts_with(&format!("{k}\\")) || rel.first().is_some_and(|f| f.eq_ignore_ascii_case(k)) {
            return (v.to_string(), true);
        }
    }
    let name = match rel.as_slice() {
        [] => "Unknown app".into(),
        [one, ..] if !["microsoft", "google", "programs"].contains(&one.to_lowercase().as_str()) => one.clone(),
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

        let dirs = KnownDirs { local_appdata: Some(local), appdata: Some(roaming), ..Default::default() };
        assert_eq!(expand(r"%LOCALAPPDATA%\Mozilla\Firefox\Profiles\*\cache2", &dirs).len(), 2);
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
        let no = ["thumbcache_32.db.bak", "notes.db", "ExplorerStartupLog.etl", "iconcache.txt", "my thumbcache_1.db"];
        for n in yes {
            assert!(covers(r.only_files, 0, n, 0), "{n}");
        }
        for n in no {
            assert!(!covers(r.only_files, 0, n, 0), "{n}");
        }
        // Only the thumbnail rule may clean in this build.
        assert_eq!(RULES.iter().filter(|r| r.cleanup).count(), 1);
        let ids: std::collections::HashSet<_> = RULES.iter().map(|r| r.id).collect();
        assert_eq!(ids.len(), RULES.len(), "rule ids are unique");
        assert!(!ids.contains(""));
    }

    #[test]
    fn an_unknown_timestamp_is_never_old_enough() {
        // 0 is what an unreadable or pre-1970 timestamp becomes.
        assert!(!covers(&[], 1000, "a.tmp", 0), "a file with no known age passed a 7-day limit");
        assert!(covers(&[], 0, "a.tmp", 0), "no age limit: still counted");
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
            fs::create_dir_all(base.join("Microsoft").join("Edge").join("User Data").join("Default").join(d)).unwrap();
        }
        let dirs = KnownDirs { local_appdata: Some(base.clone()), ..Default::default() };
        let found: Vec<_> = find_chromium_caches(&dirs).into_iter().map(|c| (c.app, c.dirs.len())).collect();
        eprintln!("SKIP LIST: found {found:?}");
        fs::remove_dir_all(&base).unwrap();
        assert!(found.iter().all(|(app, _)| app != "Windows"), "searched inside Microsoft\\Windows: {found:?}");
        assert!(found.iter().any(|(app, _)| app == "Microsoft Edge"), "{found:?}");
    }

    #[test]
    fn no_rule_promises_you_stay_signed_in() {
        // Decision 24: Mopper can't check sign-ins, so it doesn't promise them.
        for r in RULES {
            assert!(!r.consequence.contains("You stay signed in"), "{}: {}", r.id, r.consequence);
        }
    }

    #[test]
    fn age_limit_skips_new_files() {
        assert!(covers(&[], 1000, "a.tmp", 999));
        assert!(!covers(&[], 1000, "a.tmp", 1000));
        assert!(covers(&[], 0, "a.tmp", u64::MAX));
    }
}
