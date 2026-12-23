//! Explains any folder or file you click: what it is, what removing it would
//! do, and how Mopper knows. Consequence first, evidence second (decision 8).

use crate::leftovers::{owner_with_dirs, protected_kind, ProtectedKind};
use crate::platform::{comps, is_within, norm, rel_comps, InstalledApp, KnownDirs};
use crate::rules;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Removing it would break Windows or an app.
    Keep,
    /// Your own files.
    Personal,
    /// Belongs to an installed app; uninstall the app instead.
    AppData,
    /// Mopper isn't sure.
    Review,
}

#[derive(Clone, Debug)]
pub struct Explanation {
    pub verdict: Verdict,
    pub badge: String,
    pub consequence: String,
    pub evidence: Vec<String>,
}

fn ex(
    verdict: Verdict,
    badge: &str,
    consequence: impl Into<String>,
    evidence: &[&str],
) -> Explanation {
    Explanation {
        verdict,
        badge: badge.into(),
        consequence: consequence.into(),
        evidence: evidence.iter().map(|s| s.to_string()).collect(),
    }
}

pub struct Context<'a> {
    pub dirs: &'a KnownDirs,
    pub apps: &'a [InstalledApp],
    pub apps_loaded: bool,
}

fn explain_protected(kind: ProtectedKind, top: &str, place: &str) -> Explanation {
    match kind {
        ProtectedKind::WindowsComponent => {
            if top.eq_ignore_ascii_case("microsoft") || top.eq_ignore_ascii_case("packages") {
                ex(
                    Verdict::AppData,
                    "Windows & Microsoft apps",
                    "Settings and data for Windows and Microsoft apps. Deleting files here can reset or break them. Mopper lists what's safe to clean under Caches & temporary files.",
                    &[&format!("It's inside the {top} folder in {place}.")],
                )
            } else {
                ex(
                    Verdict::Keep,
                    "Part of Windows",
                    "Used by Windows or built-in Microsoft components. Deleting files here can reset or break Windows features. Mopper lists any parts that are safe to clean under Caches & temporary files.",
                    &[&format!("“{top}” is a known Windows component folder in {place}.")],
                )
            }
        }
        ProtectedKind::PerUserPrograms => ex(
            Verdict::Keep,
            "Installed apps (for you)",
            "Apps installed just for your account live in subfolders here. Deleting this folder would remove or break them. Open it to see which app is using the space, or uninstall apps from Settings › Apps.",
            &[&format!("“{top}” in {place} holds apps installed for your account only.")],
        ),
        ProtectedKind::HardwareVendor => ex(
            Verdict::Keep,
            "Hardware & driver data",
            "Settings, caches or support files for your PC's graphics or hardware drivers. Deleting the whole folder can reset driver settings or break companion software. Mopper lists safe shader caches under Caches & temporary files.",
            &[&format!("“{top}” is a known hardware or graphics vendor folder in {place}, whose drivers are often listed under different names.")],
        ),
        ProtectedKind::DeveloperRuntime => ex(
            Verdict::AppData,
            "Developer tool or runtime",
            "Data, packages or caches for a developer runtime or command-line tool. Removing it can break builds or require re-downloading packages, and these tools often don't appear in Windows' installed-programs list.",
            &[&format!("“{top}” is a known developer tool, package manager or runtime folder in {place}.")],
        ),
        ProtectedKind::GenericName => ex(
            Verdict::Review,
            "Generic folder name",
            format!("“{top}” is too generic a name to tell which app created it. It could belong to an active app or a tool you still use, so Mopper doesn't treat it as a leftover. Open it and look for an app name or files you recognise."),
            &[&format!("“{top}” is a generic folder name in {place} that says nothing about which app owns it.")],
        ),
        ProtectedKind::Mopper => ex(
            Verdict::AppData,
            "Mopper",
            "Mopper's own folder on this PC, used only if you turn on opt-in scan history. Removing it clears your saved history; you can also remove it anytime with Forget history.",
            &[&format!("“{top}” in {place} is Mopper's own data folder.")],
        ),
    }
}

fn app_evidence(top: &str, app: &InstalledApp, place: Option<&str>) -> String {
    let pub_part = if app.publisher.is_empty() {
        String::new()
    } else {
        format!(" by {}", app.publisher)
    };
    match place {
        Some(p) => format!(
            "The folder name “{top}” in {p} matches {}{pub_part} {}.",
            app.name,
            app.source.place()
        ),
        None => format!(
            "The folder name “{top}” matches {}{pub_part} {}.",
            app.name,
            app.source.place()
        ),
    }
}

#[derive(Clone, Copy)]
enum AppRootKind {
    ProgramFiles,
    PerUserPrograms,
    AppData,
}

fn explain_app_root(
    root: &Path,
    top: &str,
    place: &str,
    kind: AppRootKind,
    cx: &Context,
) -> Option<Explanation> {
    if let Some(protected) = protected_kind(top) {
        return Some(explain_protected(protected, top, place));
    }
    let top_path = root.join(top);
    if let Some(app) = owner_with_dirs(&top_path, top, cx.apps, cx.dirs) {
        return Some(match kind {
            AppRootKind::ProgramFiles => ex(
                Verdict::AppData,
                &format!("Part of {}", app.name),
                format!("This is part of {}, which is installed. Deleting files here can break it. To remove it, uninstall {} from Settings › Apps.", app.name, app.name),
                &[&app_evidence(top, app, Some(place))],
            ),
            AppRootKind::PerUserPrograms => ex(
                Verdict::AppData,
                &format!("Part of {}", app.name),
                format!("This is part of {}, which is installed for your account. Deleting files here can break it. To remove it, uninstall {} from Settings › Apps.", app.name, app.name),
                &[&app_evidence(top, app, Some(place))],
            ),
            AppRootKind::AppData => ex(
                Verdict::AppData,
                &format!("{} data", app.name),
                format!("Settings and data for {}, which is installed. Deleting it resets the app and may delete things it stores here, such as sign-ins, projects or saves.", app.name),
                &[&app_evidence(top, app, None)],
            ),
        });
    }
    if cx.apps_loaded && !top.starts_with('.') && !top.starts_with('{') {
        let (other_example, location_evidence) = match kind {
            AppRootKind::ProgramFiles => (
                "a driver",
                format!("It's in {place}, where apps installed for everyone live."),
            ),
            AppRootKind::PerUserPrograms => (
                "a game launcher",
                format!("It's in {place}, where per-user apps install."),
            ),
            AppRootKind::AppData => (
                "a game launcher",
                format!("It's in {place}, where apps keep their own data."),
            ),
        };
        return Some(ex(
            Verdict::Review,
            "Possibly left behind",
            format!("Mopper couldn't match “{top}” to an installed app. It may be left over from an app you removed — or belong to a portable app, {other_example} or a command-line tool. Open it and look for an app name you recognise."),
            &[
                &format!("No Mopper cleanup rule or protected Windows, driver or runtime category matched “{top}”."),
                &format!("“{top}” matched none of the {}.", crate::leftovers::compared_with(cx.apps)),
                &location_evidence,
            ],
        ));
    }
    None
}

pub fn explain(path: &Path, is_file: bool, cx: &Context) -> Explanation {
    let parts = comps(path);
    let name = parts.last().cloned().unwrap_or_default();
    let lname = name.to_lowercase();
    let at_root = parts.len() == 2;
    let d = cx.dirs;

    if is_file && at_root {
        match lname.as_str() {
            "pagefile.sys" => return ex(Verdict::Keep, "Windows virtual memory",
                "Windows uses this as extra memory. It can't be deleted while Windows runs. To make it smaller, change Virtual memory in Advanced system settings.",
                &["pagefile.sys in the root of a drive is the Windows page file."]),
            "hiberfil.sys" => return ex(Verdict::Keep, "Hibernation file",
                "Holds your memory contents when the PC hibernates and powers Fast Startup. Turning hibernation off removes it, but you lose Hibernate and Fast Startup.",
                &["hiberfil.sys in the root of the system drive is the Windows hibernation file."]),
            "swapfile.sys" => return ex(Verdict::Keep, "Windows swap file",
                "Used by Windows to suspend and resume Store apps. Windows manages its size; it can't be deleted while Windows runs.",
                &["swapfile.sys in the root of a drive is managed by Windows."]),
            _ => {}
        }
    }

    // Known cleanup rules (static path match, no disk I/O).
    if let Some(rule) = rules::match_path(path, d) {
        let consequence = if rule.may_clean() {
            format!("{} If the scan finds enough eligible files, they appear under Caches & temporary files.", rule.consequence)
        } else if !rule.hold.is_empty() {
            format!("{} {}", rule.consequence, rule.hold)
        } else {
            rule.consequence.to_string()
        };
        return ex(
            Verdict::Review,
            rule.title,
            consequence,
            &[
                rule.evidence,
                &format!("Matches Mopper's “{}” rule for {}.", rule.title, rule.app),
            ],
        );
    }

    // Windows itself.
    if let Some(win) = &d.windir {
        if is_within(path, win) {
            let rel = rel_comps(path, win);
            let first = rel.first().map(|s| s.to_lowercase()).unwrap_or_default();
            return match first.as_str() {
                "winsxs" => ex(Verdict::Keep, "Part of Windows",
                    "This is the Windows component store. Deleting files here can stop Windows from updating or starting. Windows can trim it safely: Disk Cleanup › Clean up system files › Windows Update Cleanup.",
                    &["WinSxS inside the Windows folder is the component store.",
                      "Many files here are hard links shared with System32, so the real space on disk is smaller than the logical size shown. Use Check space on disk to measure allocated space and shared links."]),
                "installer" => ex(Verdict::Keep, "Part of Windows",
                    "Windows Installer keeps a copy of every installed app's setup here. Without it, those apps can't be updated, repaired or uninstalled.",
                    &["C:\\Windows\\Installer is the Windows Installer cache."]),
                _ => ex(Verdict::Keep, "Part of Windows",
                    "This is part of Windows. Deleting files here can stop apps or Windows itself from working. Mopper lists the parts that are safe to clean under Caches & temporary files.",
                    &["It's inside the Windows folder."]),
            };
        }
    }

    if at_root {
        match lname.as_str() {
            "system volume information" => return ex(Verdict::Keep, "Restore points",
                "Holds System Restore points and file history snapshots. Manage its size in Control Panel › System › System Protection › Configure.",
                &["System Volume Information is where Windows keeps restore points and volume shadow copies.",
                  "Mopper can't look inside it, so its size may show as zero."]),
            "$recycle.bin" => return ex(Verdict::Review, "Recycle Bin",
                "Files you deleted. Emptying the Recycle Bin removes them permanently.",
                &["$Recycle.Bin is the Recycle Bin's storage on this drive."]),
            "windows.old" => return ex(Verdict::Review, "Previous Windows",
                "Your previous Windows installation, kept so you can go back after an upgrade. Windows removes it automatically after about 10 days. To remove it sooner, use Settings › System › Storage › Temporary files › Previous Windows installation(s). You lose the option to go back.",
                &["Windows.old is created by Windows upgrades."]),
            "recovery" | "$winreagent" | "boot" | "efi" | "$windows.~bt" | "$windows.~ws" => return ex(Verdict::Keep, "Windows recovery",
                "Windows uses this to repair, reset or upgrade itself. Leave it in place.",
                &["Windows creates this folder in the root of the drive for recovery or upgrades."]),
            "users" => return ex(Verdict::Personal, "Everyone's files",
                "Every account's files and app settings. Open it to see which profile and folder is using the space.",
                &["Users holds each account's profile folder."]),
            "perflogs" => return ex(Verdict::Review, "Performance logs",
                "Performance logs from Windows diagnostics. Usually empty or small; safe to leave.",
                &["PerfLogs is created by Windows for Performance Monitor."]),
            _ => {}
        }
    }

    for (pf, label) in [
        (&d.program_files, "Program Files"),
        (&d.program_files_x86, "Program Files (x86)"),
    ] {
        if let Some(pf) = pf {
            if norm(path) == norm(pf) {
                return ex(Verdict::Keep, "Installed apps",
                    format!("Apps installed for everyone on this PC. To free space, uninstall apps from Settings › Apps rather than deleting their folders from {label}."),
                    &["This is a Windows Program Files folder."]);
            }
        }
    }

    // Per-user Programs container (AppData\Local\Programs): handle before
    // installed-app location/owner checks so Programs itself is never
    // attributed to a single child app, while subfolders still match theirs.
    if let Some(local) = &d.local_appdata {
        let programs = local.join("Programs");
        if norm(path) == norm(&programs) {
            return ex(
                Verdict::Keep,
                "Installed apps (for you)",
                "Apps installed just for your account live in subfolders here. Deleting this folder would remove or break all of them. Open it to see which app is using the space, or uninstall apps from Settings › Apps.",
                &["AppData\\Local\\Programs is where Windows apps install when they install for your account only."],
            );
        }
    }

    // Installed apps (exact install location match, ignoring overly broad shared roots).
    if let Some((app, loc)) = cx
        .apps
        .iter()
        .filter_map(|a| crate::uninstall::own_folder(a, d).map(|l| (a, l)))
        .find(|(_, l)| is_within(path, l))
    {
        return ex(
            Verdict::AppData,
            &format!("Part of {}", app.name),
            format!(
                "This is part of {}. Deleting files here can break it. To remove it, uninstall {} — Mopper will look for its leftovers afterwards.",
                app.name, app.name
            ),
            &[&format!(
                "Windows lists {} as installed at {}.",
                app.name,
                loc.display()
            )],
        );
    }

    // Subfolders inside Program Files / Program Files (x86).
    for (pf, label) in [
        (&d.program_files, "Program Files"),
        (&d.program_files_x86, "Program Files (x86)"),
    ] {
        let Some(pf) = pf else { continue };
        if is_within(path, pf) {
            let top = rel_comps(path, pf)
                .into_iter()
                .next()
                .unwrap_or_else(|| name.clone());
            let top_lower = top.to_lowercase();
            match top_lower.as_str() {
                "common files" => {
                    return ex(
                        Verdict::Keep,
                        "Shared app files",
                        "Shared libraries and components used by multiple installed apps and Windows features. Deleting files here can break apps that depend on them.",
                        &[&format!("Common Files inside {label} holds shared components for installed apps.")],
                    );
                }
                "windowsapps" | "modifiablewindowsapps" => {
                    return ex(
                        Verdict::Keep,
                        "Microsoft Store apps",
                        "Installed Microsoft Store apps live here. Windows manages this folder; to free space, uninstall apps from Settings › Apps.",
                        &[&format!("{top} inside {label} is where Windows stores Microsoft Store apps.")],
                    );
                }
                "dotnet" => {
                    return ex(
                        Verdict::Keep,
                        ".NET runtime",
                        "The Microsoft .NET runtime used by apps and developer tools. Removing it can stop apps built on .NET from running.",
                        &[&format!("dotnet inside {label} holds installed .NET runtimes and SDKs.")],
                    );
                }
                _ => {}
            }
            if let Some(explanation) =
                explain_app_root(pf, &top, label, AppRootKind::ProgramFiles, cx)
            {
                return explanation;
            }
        }
    }

    // Subfolders inside AppData\Local\Programs.
    if let Some(local) = &d.local_appdata {
        let programs = local.join("Programs");
        if is_within(path, &programs) {
            let top = rel_comps(path, &programs)
                .into_iter()
                .next()
                .unwrap_or_else(|| name.clone());
            if let Some(explanation) = explain_app_root(
                &programs,
                &top,
                "your per-user Programs folder",
                AppRootKind::PerUserPrograms,
                cx,
            ) {
                return explanation;
            }
        }
    }

    // The user's profile.
    if let Some(home) = &d.userprofile {
        if norm(path) == norm(home) {
            return ex(Verdict::Personal, "Your profile",
                "Your personal folders and every app's settings. Open it to see what's using the space.",
                &["This is your user profile folder."]);
        }
        let rel = rel_comps(path, home);
        if let Some(first_raw) = rel.first() {
            let first = first_raw.to_lowercase();
            if rel.len() == 1 && first == "appdata" {
                return ex(Verdict::AppData, "App settings & data",
                    "Settings, caches and data for every app you use. Deleting it would reset or break most apps. Mopper lists what's safe to clean inside it.",
                    &["AppData holds per-user app data (Local, LocalLow and Roaming)."]);
            }
            if first != "appdata" {
                let personal = |what: &str| {
                    ex(Verdict::Personal, "Your files",
                    format!("{what} Mopper never recommends removing them. Deleted files are gone for good unless you have a backup."),
                    &["It's one of the standard personal folders in your user profile."])
                };
                match first.as_str() {
                    "documents" => return personal("Your documents."),
                    "desktop" => return personal("Files on your desktop."),
                    "pictures" => return personal("Your photos and images."),
                    "videos" => return personal("Your videos."),
                    "music" => return personal("Your music."),
                    "3d objects" => return personal("Your 3D files."),
                    "contacts" | "favorites" | "links" | "searches" => return personal("Standard Windows folder for your personal items."),
                    "saved games" => return ex(Verdict::Personal, "Saved games",
                        "Game save files stored in your Windows profile. Mopper never recommends removing them. Deleting files here can permanently lose your game progress unless you have a backup.",
                        &["Saved Games is a standard Windows folder where games store save data."]),
                    "downloads" => return ex(Verdict::Personal, "Your downloads",
                        "Things you downloaded — often old installers, ZIP files and videos. Open it and sort by size to review what you still need.",
                        &["Downloads is the default save location for web browsers."]),
                    n if n.starts_with("onedrive") => return ex(Verdict::Personal, "Synced with OneDrive",
                        "These files sync with OneDrive. Deleting them here deletes them from OneDrive and your other devices too. To save space without deleting, choose Free up space on a folder in File Explorer.",
                        &["The folder name and location match OneDrive's sync folder.",
                          "Cloud-only placeholders take 0 B on this PC and are counted separately from local files."]),
                    ".vscode" => return ex(Verdict::AppData, "VS Code extensions & settings",
                        "Extensions and local settings for Visual Studio Code. Removing it deletes installed extensions; VS Code recreates the folder when it runs.",
                        &[".vscode in your user profile is where Visual Studio Code stores extensions and local data."]),
                    ".cargo" => return ex(Verdict::AppData, "Rust (Cargo) tools & cache",
                        "Rust packages, downloaded crate caches and tools installed with Cargo. Removing it deletes cached downloads and tools installed with cargo install; Cargo downloads crates again when you build.",
                        &[".cargo in your user profile is the Rust Cargo home folder."]),
                    ".rustup" => return ex(Verdict::AppData, "Rust toolchains (rustup)",
                        "Installed Rust compilers and toolchains managed by rustup. Deleting it breaks Rust builds until you reinstall toolchains; manage toolchains with rustup instead.",
                        &[".rustup in your user profile is where rustup stores Rust toolchains."]),
                    ".ssh" => return ex(Verdict::Personal, "SSH keys & config",
                        "Your SSH private keys, known hosts and connection settings. Deleting these can lock you out of remote servers and Git repositories.",
                        &[".ssh in your user profile stores SSH keys and configuration."]),
                    ".gradle" | ".m2" | ".npm" | ".nuget" | ".android" | ".conda" | ".cache" => return ex(Verdict::AppData, "Developer tool or runtime",
                        "Packages, caches or configuration for a developer tool or runtime. Removing it can break builds or require re-downloading packages.",
                        &[&format!("{first_raw} in your user profile is a known developer tool or runtime folder.")]),
                    _ => {}
                }
            }
        }
    }

    // App data folders under AppData / ProgramData.
    let locallow = d.locallow_appdata.clone().or_else(|| {
        d.userprofile
            .as_ref()
            .map(|h| h.join("AppData").join("LocalLow"))
    });
    let app_roots = [
        (d.appdata.as_deref(), "Roaming AppData"),
        (d.local_appdata.as_deref(), "Local AppData"),
        (locallow.as_deref(), "LocalLow AppData"),
        (d.programdata.as_deref(), "ProgramData"),
    ];
    for (root, place) in app_roots {
        let Some(root) = root else { continue };
        if norm(path) == norm(root) {
            return ex(Verdict::AppData, "App settings & data",
                format!("{place} holds settings and data for many apps. Deleting it would reset or break them. Open it to see which app is using the space."),
                &[&format!("This is the {place} folder.")]);
        }
        if is_within(path, root) {
            // The app folder is the first component below the root.
            let top = rel_comps(path, root)
                .into_iter()
                .next()
                .unwrap_or_else(|| name.clone());
            if let Some(explanation) = explain_app_root(root, &top, place, AppRootKind::AppData, cx)
            {
                return explanation;
            }
        }
    }

    let mut evidence = vec![
        "No Mopper cleanup rule, Windows folder or protected category matches this location."
            .to_string(),
    ];
    if cx.apps_loaded {
        evidence.push(format!(
            "Matched none of the {}.",
            crate::leftovers::compared_with(cx.apps)
        ));
    } else {
        evidence.push("Mopper is still reading your installed apps.".to_string());
    }
    Explanation {
        verdict: Verdict::Review,
        badge: "Not identified".into(),
        consequence: "Mopper doesn't know which app created this. Removing it could break an app, a portable app or a command-line tool, or delete files someone needs. Open it and look for names or file types you recognise.".into(),
        evidence,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample_dirs() -> KnownDirs {
        KnownDirs {
            windir: Some(r"C:\Windows".into()),
            userprofile: Some(r"C:\Users\a".into()),
            appdata: Some(r"C:\Users\a\AppData\Roaming".into()),
            local_appdata: Some(r"C:\Users\a\AppData\Local".into()),
            locallow_appdata: Some(r"C:\Users\a\AppData\LocalLow".into()),
            temp: Some(r"C:\Users\a\AppData\Local\Temp".into()),
            programdata: Some(r"C:\ProgramData".into()),
            program_files: Some(r"C:\Program Files".into()),
            program_files_x86: Some(r"C:\Program Files (x86)".into()),
            ..Default::default()
        }
    }

    #[test]
    fn explains_common_places() {
        let dirs = sample_dirs();
        let apps = vec![InstalledApp {
            name: "Blender".into(),
            publisher: "Blender Foundation".into(),
            location: Some(r"C:\Program Files\Blender Foundation".into()),
            ..Default::default()
        }];
        let cx = Context {
            dirs: &dirs,
            apps: &apps,
            apps_loaded: true,
        };
        let v = |p: &str| explain(&PathBuf::from(p), false, &cx).verdict;
        assert_eq!(v(r"C:\Windows\WinSxS"), Verdict::Keep);
        assert_eq!(v(r"C:\Users\a\Documents"), Verdict::Personal);
        assert_eq!(
            v(r"C:\Program Files\Blender Foundation\Blender 4.2"),
            Verdict::AppData
        );
        assert_eq!(
            v(r"C:\Users\a\AppData\Roaming\Blender Foundation\Blender"),
            Verdict::AppData
        );
        assert_eq!(v(r"C:\Users\a\AppData\Roaming\OldThing"), Verdict::Review);
    }

    #[test]
    fn protected_folders_never_return_possibly_left_behind() {
        let dirs = sample_dirs();
        let cx = Context {
            dirs: &dirs,
            apps: &[],
            apps_loaded: true,
        };
        for folder in [
            "Temp",
            "Programs",
            "D3DSCache",
            "CrashDumps",
            "NVIDIA",
            "AMD",
            "pip",
            "cargo",
            "mopper",
            "Data",
        ] {
            let p = PathBuf::from(format!(r"C:\Users\a\AppData\Local\{folder}"));
            let res = explain(&p, false, &cx);
            assert_ne!(
                res.badge, "Possibly left behind",
                "{folder} was mislabeled: {res:?}"
            );
            assert_ne!(
                res.badge, "Not identified",
                "{folder} was not identified: {res:?}"
            );
        }
        // Exhaustively verify every entry in leftovers::PROTECTED.
        for &(name, _) in crate::leftovers::protected_entries() {
            let p = PathBuf::from(format!(r"C:\Users\a\AppData\Local\{name}"));
            let res = explain(&p, false, &cx);
            assert_ne!(
                res.badge, "Possibly left behind",
                "protected entry '{name}' was mislabeled: {res:?}"
            );
        }
    }

    #[test]
    fn programs_container_is_not_attributed_to_child_app() {
        let dirs = sample_dirs();
        let apps = vec![
            InstalledApp {
                name: "SomeApp".into(),
                publisher: "SomePub".into(),
                location: Some(r"C:\Users\a\AppData\Local\Programs\SomeApp".into()),
                ..Default::default()
            },
            InstalledApp {
                name: "NameOnlyApp".into(),
                publisher: "OtherPub".into(),
                location: None,
                ..Default::default()
            },
        ];
        let cx = Context {
            dirs: &dirs,
            apps: &apps,
            apps_loaded: true,
        };

        let container = explain(Path::new(r"C:\Users\a\AppData\Local\Programs"), false, &cx);
        assert_eq!(container.verdict, Verdict::Keep);
        assert_eq!(container.badge, "Installed apps (for you)");
        assert!(!container.badge.contains("SomeApp"), "{container:?}");
        assert!(!container.consequence.contains("SomeApp"), "{container:?}");

        let child_loc = explain(
            Path::new(r"C:\Users\a\AppData\Local\Programs\SomeApp"),
            false,
            &cx,
        );
        assert_eq!(child_loc.verdict, Verdict::AppData);
        assert_eq!(child_loc.badge, "Part of SomeApp");

        let child_name = explain(
            Path::new(r"C:\Users\a\AppData\Local\Programs\NameOnlyApp"),
            false,
            &cx,
        );
        assert_eq!(child_name.verdict, Verdict::AppData);
        assert_eq!(child_name.badge, "Part of NameOnlyApp");
    }

    #[test]
    fn rule_matched_paths_return_rule_backed_text() {
        let dirs = sample_dirs();
        let cx = Context {
            dirs: &dirs,
            apps: &[],
            apps_loaded: true,
        };

        let temp = explain(Path::new(r"C:\Users\a\AppData\Local\Temp"), false, &cx);
        assert_eq!(temp.badge, "Your temporary files");
        assert!(temp
            .consequence
            .contains("Only files older than 7 days are counted"));
        assert!(temp.consequence.contains("Caches & temporary files"));
        assert!(temp.evidence.iter().any(|e| e.contains("user TEMP folder")));

        let d3d = explain(Path::new(r"C:\Users\a\AppData\Local\D3DSCache"), false, &cx);
        assert_eq!(d3d.badge, "DirectX shader cache");
        assert!(!d3d.consequence.contains("Mopper lists this"));
        assert!(d3d.consequence.contains("Games and apps rebuild shaders"));
        assert!(d3d.consequence.contains("Caches & temporary files"));
        assert!(d3d
            .evidence
            .iter()
            .any(|e| e.contains("DirectX stores compiled shaders")));

        let nv = explain(
            Path::new(r"C:\Users\a\AppData\Local\NVIDIA\DXCache"),
            false,
            &cx,
        );
        assert_eq!(nv.badge, "NVIDIA shader cache");
        assert!(nv.consequence.contains("Games rebuild these shaders"));
        assert!(nv
            .evidence
            .iter()
            .any(|e| e.contains("NVIDIA driver keeps compiled shaders")));
    }

    #[test]
    fn explains_locallow_program_files_subfolders_and_modern_profile_folders() {
        let dirs = sample_dirs();
        let apps = vec![InstalledApp {
            name: "Blender".into(),
            publisher: "Blender Foundation".into(),
            location: None,
            ..Default::default()
        }];
        let cx = Context {
            dirs: &dirs,
            apps: &apps,
            apps_loaded: true,
        };

        let locallow = explain(Path::new(r"C:\Users\a\AppData\LocalLow"), false, &cx);
        assert_eq!(locallow.verdict, Verdict::AppData);
        assert_ne!(locallow.badge, "Not identified");
        assert!(locallow.consequence.contains("LocalLow AppData"));

        let locallow_app = explain(
            Path::new(r"C:\Users\a\AppData\LocalLow\Blender Foundation"),
            false,
            &cx,
        );
        assert_eq!(locallow_app.verdict, Verdict::AppData);
        assert_eq!(locallow_app.badge, "Blender data");

        let common = explain(Path::new(r"C:\Program Files\Common Files"), false, &cx);
        assert_eq!(common.verdict, Verdict::Keep);
        assert_eq!(common.badge, "Shared app files");

        let winapps = explain(Path::new(r"C:\Program Files\WindowsApps"), false, &cx);
        assert_eq!(winapps.verdict, Verdict::Keep);
        assert_eq!(winapps.badge, "Microsoft Store apps");

        let dotnet = explain(Path::new(r"C:\Program Files\dotnet"), false, &cx);
        assert_eq!(dotnet.verdict, Verdict::Keep);
        assert_eq!(dotnet.badge, ".NET runtime");

        let pf_owner = explain(Path::new(r"C:\Program Files\Blender"), false, &cx);
        assert_eq!(pf_owner.verdict, Verdict::AppData);
        assert_eq!(pf_owner.badge, "Part of Blender");

        let saved_games = explain(Path::new(r"C:\Users\a\Saved Games"), false, &cx);
        assert_eq!(saved_games.verdict, Verdict::Personal);
        assert_eq!(saved_games.badge, "Saved games");

        for (sub, expected_badge) in [
            (".vscode", "VS Code extensions & settings"),
            (".cargo", "Rust (Cargo) tools & cache"),
            (".rustup", "Rust toolchains (rustup)"),
        ] {
            let res = explain(&PathBuf::from(format!(r"C:\Users\a\{sub}")), false, &cx);
            assert_eq!(res.verdict, Verdict::AppData, "{sub}");
            assert_eq!(res.badge, expected_badge, "{sub}");
        }
    }

    #[test]
    fn program_files_and_per_user_programs_protected_leftover_and_loading_branches() {
        let dirs = sample_dirs();
        let apps = vec![InstalledApp {
            name: "Blender".into(),
            publisher: "Blender Foundation".into(),
            location: None,
            ..Default::default()
        }];
        let loaded = Context {
            dirs: &dirs,
            apps: &apps,
            apps_loaded: true,
        };
        let loading = Context {
            dirs: &dirs,
            apps: &[],
            apps_loaded: false,
        };

        // Protected categories inside Program Files and AppData\Local\Programs.
        let pf_protected = explain(Path::new(r"C:\Program Files\NVIDIA"), false, &loaded);
        assert_eq!(pf_protected.verdict, Verdict::Keep);
        assert_eq!(pf_protected.badge, "Hardware & driver data");
        assert!(pf_protected
            .evidence
            .iter()
            .any(|e| e.contains("“NVIDIA”") && e.contains("in Program Files")));

        let per_user_protected = explain(
            Path::new(r"C:\Users\a\AppData\Local\Programs\deno"),
            false,
            &loaded,
        );
        assert_eq!(per_user_protected.verdict, Verdict::AppData);
        assert_eq!(per_user_protected.badge, "Developer tool or runtime");
        assert!(per_user_protected
            .evidence
            .iter()
            .any(|e| e.contains("“deno”") && e.contains("in your per-user Programs folder")));

        // Owned apps preserve container-specific copy and app_evidence place handling.
        let pf_owned = explain(Path::new(r"C:\Program Files\Blender"), false, &loaded);
        assert_eq!(pf_owned.verdict, Verdict::AppData);
        assert_eq!(pf_owned.badge, "Part of Blender");
        assert_eq!(
            pf_owned.consequence,
            "This is part of Blender, which is installed. Deleting files here can break it. To remove it, uninstall Blender from Settings › Apps."
        );
        assert!(pf_owned.evidence[0].contains("“Blender” in Program Files matches Blender"));

        let per_user_owned = explain(
            Path::new(r"C:\Users\a\AppData\Local\Programs\Blender"),
            false,
            &loaded,
        );
        assert_eq!(per_user_owned.verdict, Verdict::AppData);
        assert_eq!(per_user_owned.badge, "Part of Blender");
        assert_eq!(
            per_user_owned.consequence,
            "This is part of Blender, which is installed for your account. Deleting files here can break it. To remove it, uninstall Blender from Settings › Apps."
        );
        assert!(per_user_owned.evidence[0]
            .contains("“Blender” in your per-user Programs folder matches Blender"));

        let appdata_owned = explain(
            Path::new(r"C:\Users\a\AppData\Roaming\Blender"),
            false,
            &loaded,
        );
        assert_eq!(appdata_owned.verdict, Verdict::AppData);
        assert_eq!(appdata_owned.badge, "Blender data");
        assert!(appdata_owned.evidence[0].contains("“Blender” matches Blender"));
        assert!(!appdata_owned.evidence[0].contains("in Roaming AppData"));

        // Leftover fallback preserves container-specific copy and evidence strings.
        let pf_leftover = explain(Path::new(r"C:\Program Files\MysteryApp"), false, &loaded);
        assert_eq!(pf_leftover.verdict, Verdict::Review);
        assert_eq!(pf_leftover.badge, "Possibly left behind");
        assert_eq!(
            pf_leftover.consequence,
            "Mopper couldn't match “MysteryApp” to an installed app. It may be left over from an app you removed — or belong to a portable app, a driver or a command-line tool. Open it and look for an app name you recognise."
        );
        assert_eq!(pf_leftover.evidence.len(), 3);
        assert_eq!(
            pf_leftover.evidence[0],
            "No Mopper cleanup rule or protected Windows, driver or runtime category matched “MysteryApp”."
        );
        assert!(pf_leftover.evidence[1].starts_with("“MysteryApp” matched none of the "));
        assert_eq!(
            pf_leftover.evidence[2],
            "It's in Program Files, where apps installed for everyone live."
        );

        let per_user_leftover = explain(
            Path::new(r"C:\Users\a\AppData\Local\Programs\MysteryApp"),
            false,
            &loaded,
        );
        assert_eq!(per_user_leftover.verdict, Verdict::Review);
        assert_eq!(per_user_leftover.badge, "Possibly left behind");
        assert_eq!(
            per_user_leftover.consequence,
            "Mopper couldn't match “MysteryApp” to an installed app. It may be left over from an app you removed — or belong to a portable app, a game launcher or a command-line tool. Open it and look for an app name you recognise."
        );
        assert_eq!(per_user_leftover.evidence.len(), 3);
        assert_eq!(
            per_user_leftover.evidence[0],
            "No Mopper cleanup rule or protected Windows, driver or runtime category matched “MysteryApp”."
        );
        assert!(per_user_leftover.evidence[1].starts_with("“MysteryApp” matched none of the "));
        assert_eq!(
            per_user_leftover.evidence[2],
            "It's in your per-user Programs folder, where per-user apps install."
        );

        let appdata_leftover = explain(
            Path::new(r"C:\Users\a\AppData\Roaming\MysteryApp"),
            false,
            &loaded,
        );
        assert_eq!(appdata_leftover.verdict, Verdict::Review);
        assert_eq!(appdata_leftover.badge, "Possibly left behind");
        assert_eq!(
            appdata_leftover.consequence,
            "Mopper couldn't match “MysteryApp” to an installed app. It may be left over from an app you removed — or belong to a portable app, a game launcher or a command-line tool. Open it and look for an app name you recognise."
        );
        assert_eq!(
            appdata_leftover.evidence[2],
            "It's in Roaming AppData, where apps keep their own data."
        );

        // When apps are still loading, Program Files falls through to Not identified,
        // and AppData\Local\Programs falls through to AppData\Local's Programs protection.
        let pf_loading = explain(Path::new(r"C:\Program Files\MysteryApp"), false, &loading);
        assert_eq!(pf_loading.verdict, Verdict::Review);
        assert_eq!(pf_loading.badge, "Not identified");
        assert!(pf_loading
            .evidence
            .iter()
            .any(|e| e == "Mopper is still reading your installed apps."));

        let per_user_loading = explain(
            Path::new(r"C:\Users\a\AppData\Local\Programs\MysteryApp"),
            false,
            &loading,
        );
        assert_eq!(per_user_loading.verdict, Verdict::Keep);
        assert_eq!(per_user_loading.badge, "Installed apps (for you)");
        assert!(per_user_loading.evidence.iter().any(
            |e| e == "“Programs” in Local AppData holds apps installed for your account only."
        ));
    }

    #[test]
    fn broad_install_location_does_not_claim_personal_or_other_app_folders() {
        let dirs = sample_dirs();
        let apps = vec![
            InstalledApp {
                name: "BroadPF".into(),
                publisher: "Broad".into(),
                location: Some(r"C:\Program Files".into()),
                ..Default::default()
            },
            InstalledApp {
                name: "BroadHome".into(),
                publisher: "Broad".into(),
                location: Some(r"C:\Users\a".into()),
                ..Default::default()
            },
            InstalledApp {
                name: "Blender".into(),
                publisher: "Blender Foundation".into(),
                location: Some(r"C:\Program Files\Blender Foundation".into()),
                ..Default::default()
            },
        ];
        let cx = Context {
            dirs: &dirs,
            apps: &apps,
            apps_loaded: true,
        };

        let docs = explain(Path::new(r"C:\Users\a\Documents"), false, &cx);
        assert_eq!(docs.verdict, Verdict::Personal);
        assert_eq!(docs.badge, "Your files");

        let ssh = explain(Path::new(r"C:\Users\a\.ssh"), false, &cx);
        assert_eq!(ssh.verdict, Verdict::Personal);
        assert_eq!(ssh.badge, "SSH keys & config");

        let blender = explain(
            Path::new(r"C:\Program Files\Blender Foundation\Blender 4.2"),
            false,
            &cx,
        );
        assert_eq!(blender.verdict, Verdict::AppData);
        assert_eq!(blender.badge, "Part of Blender");

        let other = explain(Path::new(r"C:\Program Files\SomeOtherApp"), false, &cx);
        assert_ne!(other.badge, "Part of BroadPF");
    }

    #[test]
    fn dot_and_brace_folders_in_app_roots_never_return_possibly_left_behind() {
        let dirs = sample_dirs();
        let cx = Context {
            dirs: &dirs,
            apps: &[],
            apps_loaded: true,
        };
        for path in [
            r"C:\Program Files\.cache",
            r"C:\Program Files\{12345678-1234-1234-1234-1234567890AB}",
            r"C:\Program Files (x86)\.hidden",
            r"C:\Program Files (x86)\{ABCDEF01-2345-6789-ABCD-EF0123456789}",
            r"C:\Users\a\AppData\Local\.cache",
            r"C:\Users\a\AppData\Local\{12345678-1234-1234-1234-1234567890AB}",
            r"C:\Users\a\AppData\Roaming\.config",
            r"C:\Users\a\AppData\Roaming\{GUID-FOLDER}",
            r"C:\ProgramData\.telemetry",
            r"C:\ProgramData\{GUID-FOLDER}",
        ] {
            let res = explain(Path::new(path), false, &cx);
            assert_eq!(res.verdict, Verdict::Review, "{path}: {res:?}");
            assert_ne!(
                res.badge, "Possibly left behind",
                "{path} must not be labeled Possibly left behind: {res:?}"
            );
            assert_eq!(res.badge, "Not identified", "{path}: {res:?}");
        }
    }

    #[test]
    fn winsxs_and_onedrive_explanations_complement_live_readouts() {
        let dirs = sample_dirs();
        let cx = Context {
            dirs: &dirs,
            apps: &[],
            apps_loaded: true,
        };
        let winsxs = explain(Path::new(r"C:\Windows\WinSxS"), false, &cx);
        assert_eq!(winsxs.verdict, Verdict::Keep);
        assert!(
            winsxs
                .evidence
                .iter()
                .any(|e| e.contains("Check space on disk")),
            "WinSxS evidence should mention Check space on disk: {:?}",
            winsxs.evidence
        );

        let onedrive = explain(Path::new(r"C:\Users\a\OneDrive"), false, &cx);
        assert_eq!(onedrive.verdict, Verdict::Personal);
        assert!(
            onedrive
                .evidence
                .iter()
                .any(|e| e.contains("Cloud-only placeholders")),
            "OneDrive evidence should mention cloud-only placeholders: {:?}",
            onedrive.evidence
        );
    }
}
