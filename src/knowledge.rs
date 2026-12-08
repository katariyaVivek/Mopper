//! Explains any folder or file you click: what it is, what removing it would
//! do, and how Mopper knows. Consequence first, evidence second (decision 8).

use crate::leftovers::{owner, squash};
use crate::platform::{comps, is_within, norm, rel_comps, InstalledApp, KnownDirs};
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

fn ex(verdict: Verdict, badge: &str, consequence: impl Into<String>, evidence: &[&str]) -> Explanation {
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

    // Windows itself.
    if let Some(win) = &d.windir {
        if is_within(path, win) {
            let rel = rel_comps(path, win);
            let first = rel.first().map(|s| s.to_lowercase()).unwrap_or_default();
            return match first.as_str() {
                "winsxs" => ex(Verdict::Keep, "Part of Windows",
                    "This is the Windows component store. Deleting files here can stop Windows from updating or starting. Windows can trim it safely: Disk Cleanup › Clean up system files › Windows Update Cleanup.",
                    &["WinSxS inside the Windows folder is the component store.",
                      "Many files here are hard links shared with System32, so the real space it uses is smaller than the size shown."]),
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

    for (pf, label) in [(&d.program_files, "Program Files"), (&d.program_files_x86, "Program Files (x86)")] {
        if let Some(pf) = pf {
            if norm(path) == norm(pf) {
                return ex(Verdict::Keep, "Installed apps",
                    format!("Apps installed for everyone on this PC. To free space, uninstall apps from Settings › Apps rather than deleting their folders from {label}."),
                    &["This is a Windows Program Files folder."]);
            }
        }
    }

    // Installed apps.
    if let Some(app) = cx.apps.iter().find(|a| a.location.as_deref().is_some_and(|l| is_within(path, l))) {
        return ex(Verdict::AppData, &format!("Part of {}", app.name),
            format!("This is part of {}. Deleting files here can break it. To remove it, uninstall {} — Mopper will look for its leftovers afterwards.", app.name, app.name),
            &[&format!("Windows lists {} as installed at {}.", app.name, app.location.as_deref().unwrap().display())]);
    }

    // The user's profile.
    if let Some(home) = &d.userprofile {
        if norm(path) == norm(home) {
            return ex(Verdict::Personal, "Your profile",
                "Your personal folders and every app's settings. Open it to see what's using the space.",
                &["This is your user profile folder."]);
        }
        if rel_comps(path, home).len() == 1 {
            let personal = |what: &str| ex(Verdict::Personal, "Your files",
                format!("{what} Mopper never recommends removing them. Deleted files are gone for good unless you have a backup."),
                &["It's one of the standard personal folders in your user profile."]);
            match lname.as_str() {
                "documents" => return personal("Your documents."),
                "desktop" => return personal("Files on your desktop."),
                "pictures" => return personal("Your photos and images."),
                "videos" => return personal("Your videos."),
                "music" => return personal("Your music."),
                "downloads" => return ex(Verdict::Personal, "Your downloads",
                    "Things you downloaded — often old installers, ZIP files and videos. Open it and sort by size to review what you still need.",
                    &["Downloads is the default save location for web browsers."]),
                "appdata" => return ex(Verdict::AppData, "App settings & data",
                    "Settings, caches and data for every app you use. Deleting it would reset or break most apps. Mopper lists what's safe to clean inside it.",
                    &["AppData holds per-user app data (Local, LocalLow and Roaming)."]),
                n if n.starts_with("onedrive") => return ex(Verdict::Personal, "Synced with OneDrive",
                    "These files sync with OneDrive. Deleting them here deletes them from OneDrive and your other devices too. To save space without deleting, choose Free up space on a folder in File Explorer.",
                    &["The folder name and location match OneDrive's sync folder."]),
                _ => {}
            }
        }
    }

    // App data folders under AppData / ProgramData.
    let app_roots = [
        (&d.appdata, "Roaming AppData"),
        (&d.local_appdata, "Local AppData"),
        (&d.programdata, "ProgramData"),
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
            let top = rel_comps(path, root).into_iter().next().unwrap_or(name.clone());
            let top_path = root.join(&top);
            if squash(&top) == "microsoft" || squash(&top) == "packages" {
                return ex(Verdict::AppData, "Windows & Microsoft apps",
                    "Settings and data for Windows and Microsoft apps. Deleting files here can reset or break them. Mopper lists what's safe to clean under Caches & temporary files.",
                    &[&format!("It's inside the {top} folder in {place}.")]);
            }
            if let Some(app) = owner(&top_path, &top, cx.apps) {
                return ex(Verdict::AppData, &format!("{} data", app.name),
                    format!("Settings and data for {}, which is installed. Deleting it resets the app and may delete things it stores here, such as sign-ins, projects or saves.", app.name),
                    &[&format!("The folder name “{top}” matches {}{} {}.",
                        app.name, if app.publisher.is_empty() { String::new() } else { format!(" by {}", app.publisher) }, app.source.place())]);
            }
            if cx.apps_loaded {
                return ex(Verdict::Review, "Possibly left behind",
                    format!("Mopper couldn't match “{top}” to an installed app. It may be left over from an app you removed — or belong to a portable app, a game launcher or a command-line tool. Open it and look for an app name you recognise."),
                    &[&format!("“{top}” matched none of the {}.", crate::leftovers::compared_with(cx.apps)),
                      &format!("It's in {place}, where apps keep their own data.")]);
            }
        }
    }

    ex(Verdict::Review, "Not identified",
        "Mopper doesn't know which app created this. Removing it could break that app or delete files someone needs. Open it and look for names or file types you recognise.",
        &["No Mopper rule, installed app or Windows folder matches this location."])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn explains_common_places() {
        let dirs = KnownDirs {
            windir: Some(r"C:\Windows".into()),
            userprofile: Some(r"C:\Users\a".into()),
            appdata: Some(r"C:\Users\a\AppData\Roaming".into()),
            local_appdata: Some(r"C:\Users\a\AppData\Local".into()),
            program_files: Some(r"C:\Program Files".into()),
            ..Default::default()
        };
        let apps = vec![InstalledApp {
            name: "Blender".into(),
            publisher: "Blender Foundation".into(),
            location: Some(r"C:\Program Files\Blender Foundation".into()),
            ..Default::default()
        }];
        let cx = Context { dirs: &dirs, apps: &apps, apps_loaded: true };
        let v = |p: &str| explain(&PathBuf::from(p), false, &cx).verdict;
        assert_eq!(v(r"C:\Windows\WinSxS"), Verdict::Keep);
        assert_eq!(v(r"C:\Users\a\Documents"), Verdict::Personal);
        assert_eq!(v(r"C:\Program Files\Blender Foundation\Blender 4.2"), Verdict::AppData);
        assert_eq!(v(r"C:\Users\a\AppData\Roaming\Blender Foundation\Blender"), Verdict::AppData);
        assert_eq!(v(r"C:\Users\a\AppData\Roaming\OldThing"), Verdict::Review);
    }
}
