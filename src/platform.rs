//! Operating-system calls. Everything Windows-specific lives here (plus the
//! directory enumeration in `walk.rs`). Non-Windows fallbacks exist only so the
//! code builds, tests and runs on a Linux development machine.

use crate::model::{Drive, DriveKind};
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstalledApp {
    pub name: String,
    pub publisher: String,
    pub location: Option<PathBuf>,
    pub source: AppSource,
    /// Where Windows lists it among installed programs, for uninstalling it
    /// and for seeing when it is gone (decision 27). None for Store apps and
    /// Start menu shortcuts.
    pub entry: Option<AppEntry>,
    /// Shown in Settings › Apps with a way to uninstall it: for Win32
    /// programs, not a system component, an update or a patch, and Windows has
    /// an uninstaller (or Windows Installer) for it; for Store apps, not a
    /// framework, resource package, or inbox/non-removable system package.
    pub removable: bool,
}

/// An app's entry in Windows' list of installed programs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppEntry {
    /// Under HKEY_LOCAL_MACHINE (for everyone), else HKEY_CURRENT_USER.
    pub machine: bool,
    /// The registry key, e.g. `SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Foo`.
    /// The Linux dev stand-in uses a marker file's path instead.
    pub key: String,
}

/// Why an app's uninstaller didn't start.
#[derive(Clone, Debug, PartialEq, Eq)]
// Used on Windows; the Linux stand-ins need only part of it.
#[cfg_attr(not(windows), allow(dead_code))]
pub enum NotStarted {
    /// You said no to Windows' permission prompt.
    Declined,
    /// Windows no longer lists the app as installed.
    AlreadyRemoved,
    /// Anything else, in plain English with optional collapsed diagnostics.
    Failed(crate::errors::UserError),
}

/// `%VAR%` replaced by the variable's value, as Windows expands a registry
/// string of type REG_EXPAND_SZ. An unknown variable is left as written.
// Used on Windows; the Linux stand-ins need only part of it.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn expand_vars(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('%') {
            Some(j) if j > 0 => match std::env::var(&after[..j]) {
                Ok(v) => {
                    out.push_str(&v);
                    rest = &after[j + 1..];
                }
                Err(_) => {
                    out.push('%');
                    rest = after;
                }
            },
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// An uninstall command line split into the program and its arguments: a
/// quoted program; else, for an unquoted command split on ASCII whitespace
/// (spaces and tabs), the unique prefix with an explicit file extension that
/// is a file on disk (so a planted `C:\Program.exe` or `My.exe` cannot shadow
/// a deeper `.exe`, `.bat`, `.cmd`, `.com`, `.msi`, or `.msc` uninstaller).
/// When no such file exists, a line that names an `.exe` still falls back to
/// its first `.exe` prefix so missing-file errors name it and bare names like
/// `MsiExec.exe` keep working; otherwise extensionless prefixes are probed
/// with `.exe` from longest to shortest, falling back to the first word.
// Used on Windows; the Linux stand-ins need only part of it.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn split_command(cmd: &str) -> (String, String) {
    split_command_with(cmd, |p| Path::new(p).is_file())
}

/// [`split_command`], asking `is_file` whether a path names a file.
#[cfg_attr(not(windows), allow(dead_code))]
fn split_command_with(cmd: &str, is_file: impl Fn(&str) -> bool) -> (String, String) {
    let cmd = cmd.trim();
    if let Some(rest) = cmd.strip_prefix('"') {
        return match rest.find('"') {
            Some(end) => (rest[..end].to_string(), rest[end + 1..].trim().to_string()),
            None => (rest.to_string(), String::new()),
        };
    }
    if cmd.is_empty() {
        return (String::new(), String::new());
    }
    let bytes = cmd.as_bytes();
    let mut ends = Vec::new();
    for i in 1..bytes.len() {
        if bytes[i].is_ascii_whitespace() && !bytes[i - 1].is_ascii_whitespace() {
            ends.push(i);
        }
    }
    ends.push(cmd.len());
    let split = |end: usize| (cmd[..end].to_string(), cmd[end..].trim().to_string());
    let has_ext = |p: &str| {
        let name = p.rsplit(['\\', '/']).next().unwrap_or(p);
        name.rsplit_once('.').is_some_and(|(stem, ext)| {
            !stem.is_empty() && !ext.is_empty() && !ext.bytes().any(|b| b.is_ascii_whitespace())
        })
    };
    let ends_with_exe =
        |p: &str| p.len() >= 4 && p.as_bytes()[p.len() - 4..].eq_ignore_ascii_case(b".exe");
    // A filename argument can itself complete a different existing path.
    // Do not guess which program the registry intended to launch.
    let mut candidates = ends.iter().copied().filter(|&end| {
        let prog = &cmd[..end];
        has_ext(prog) && is_file(prog)
    });
    if let Some(end) = candidates.next() {
        return if candidates.next().is_some() {
            Default::default()
        } else {
            split(end)
        };
    }
    if let Some(&first_exe) = ends.iter().find(|&&end| ends_with_exe(&cmd[..end])) {
        return split(first_exe);
    }
    for &end in ends.iter().rev() {
        let prog = &cmd[..end];
        if !has_ext(prog) {
            let with_exe = format!("{prog}.exe");
            if is_file(&with_exe) {
                return (with_exe, cmd[end..].trim().to_string());
            }
        }
    }
    split(ends[0])
}

/// Which OS system directory holds a built-in Windows binary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SystemRoot {
    /// `%SystemRoot%` from `GetWindowsDirectoryW` (e.g. `C:\Windows`).
    Windows,
    /// System32 from `GetSystemDirectoryW` (e.g. `C:\Windows\System32`).
    System32,
}

fn join_win_path(dir: &str, name: &str) -> String {
    let trimmed = dir.trim_end_matches(['\\', '/']);
    format!("{trimmed}\\{name}")
}

/// True for a Windows drive-rooted path (`C:\...`, `C:/...`) or UNC /
/// extended-length path (`\\...`).
#[cfg_attr(not(windows), allow(dead_code))]
fn is_absolute_windows_path(p: &str) -> bool {
    let b = p.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || p.starts_with(r"\\")
}

/// True for a bare executable filename with no directory separator or drive
/// qualifier (e.g. `MsiExec.exe`, `rundll32.exe`, `MsiExec`).
#[cfg_attr(not(windows), allow(dead_code))]
fn is_bare_filename(p: &str) -> bool {
    !p.is_empty() && p != "." && p != ".." && !p.contains(['\\', '/', ':'])
}

/// Resolves a built-in Windows binary under the OS-reported Windows or
/// System32 directory, failing closed if that directory is unavailable.
#[cfg_attr(not(windows), allow(dead_code))]
fn resolve_system_binary_with(
    root: SystemRoot,
    name: &str,
    windows_dir: Option<&str>,
    system_dir: Option<&str>,
) -> Result<String, String> {
    let dir = match root {
        SystemRoot::Windows => windows_dir
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Windows didn't say where it is installed".to_string())?,
        SystemRoot::System32 => system_dir
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Windows didn't say where its System32 folder is".to_string())?,
    };
    Ok(join_win_path(dir, name))
}

/// Qualifies the program name returned by [`split_command`] before passing it
/// to `ShellExecuteExW`. Absolute paths pass through unchanged; bare filenames
/// (like `MsiExec.exe` or `rundll32.exe`) are resolved strictly under
/// `system_dir` or `windows_dir`, never the application or current working
/// directory. Any other relative path or missing bare binary fails closed.
#[cfg_attr(not(windows), allow(dead_code))]
fn resolve_uninstaller_exe_with(
    file: &str,
    system_dir: Option<&str>,
    windows_dir: Option<&str>,
    is_file: impl Fn(&str) -> bool,
) -> Result<String, crate::errors::UserError> {
    let file = file.trim();
    if file.is_empty() {
        return Err(crate::errors::UserError::plain(
            "Windows has no uninstaller for it.",
        ));
    }
    if is_absolute_windows_path(file) {
        return Ok(file.to_string());
    }
    if !is_bare_filename(file) {
        return Err(crate::errors::UserError::plain(
            "The uninstaller Windows lists isn't an absolute path.",
        )
        .with_technical(file));
    }
    let sys = system_dir.filter(|s| !s.is_empty());
    let win = windows_dir.filter(|s| !s.is_empty());
    if sys.is_none() && win.is_none() {
        return Err(crate::errors::UserError::plain(
            "Windows didn't say where its system folders are.",
        ));
    }
    let has_ext = Path::new(file).extension().is_some();
    for dir in [sys, win].into_iter().flatten() {
        let candidate = join_win_path(dir, file);
        if is_file(&candidate) {
            return Ok(candidate);
        }
        if !has_ext {
            let candidate_exe = join_win_path(dir, &format!("{file}.exe"));
            if is_file(&candidate_exe) {
                return Ok(candidate_exe);
            }
        }
    }
    Err(crate::errors::UserError::plain(
        "The uninstaller Windows lists isn't in Windows' system folders.",
    )
    .with_technical(file))
}

/// A Windows Installer product code, `{8-4-4-4-12}` hex digits.
// Used on Windows; the Linux stand-ins need only part of it.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn is_product_code(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 38
        && b[0] == b'{'
        && b[37] == b'}'
        && s[1..37].char_indices().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

/// A running program, for "close it first" checks. Read only.
#[derive(Clone, Debug)]
pub struct Proc {
    /// The program's file name, e.g. `firefox.exe`.
    pub name: String,
    /// Where it was started from, when Windows lets Mopper ask.
    pub path: Option<PathBuf>,
}

/// Result of re-verifying an item immediately before it is recycled (inside
/// `IFileOperationProgressSink::PreDeleteItem` on Windows).
#[derive(Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum RecycleCheck {
    Allow,
    /// No longer a plain file/folder, bigger than allowed, or too new.
    Changed(u64),
    /// Has more than one name (a hard link).
    Linked,
    /// Cloud-only (OneDrive) file.
    Cloud,
    Failed(std::io::Error),
}

/// What happened when Mopper asked Windows to move one item to the Recycle
/// Bin.
#[derive(Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum Recycled {
    Done,
    /// Windows said it couldn't recycle the item (too big for the Bin, or the
    /// Bin is turned off for the drive), so Mopper stopped it: left in place.
    NoBin,
    /// Re-verification inside `PreDeleteItem` stopped the operation because
    /// the item changed or was swapped before it could be recycled.
    Changed(u64),
    /// Re-verification inside `PreDeleteItem` stopped the operation because
    /// the item is (or contains) a hard link.
    Linked,
    /// Re-verification inside `PreDeleteItem` stopped the operation because
    /// the item is (or contains) a cloud-only (OneDrive) file.
    Cloud,
    /// Windows reported the item gone but not in the Bin. Mopper's check
    /// before each item exists so this can't happen; it is reported if it does.
    DeletedForGood,
    Failed(std::io::Error),
}

/// Where Mopper learned that an app is on this PC.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AppSource {
    /// Windows' installed-programs list (Settings › Apps, the registry).
    #[default]
    Programs,
    /// A Microsoft Store / MSIX package.
    Store,
    /// A shortcut in the Start menu.
    Shortcut,
}

impl AppSource {
    /// "in Windows' list of installed programs", for evidence lines.
    pub fn place(self) -> &'static str {
        match self {
            AppSource::Programs => "in Windows' list of installed programs",
            AppSource::Store => "among your Microsoft Store apps",
            AppSource::Shortcut => "among your Start menu shortcuts",
        }
    }
}

/// Registry metadata for a Store / MSIX package used to classify whether it is
/// a user-removable app or a hidden framework/resource/system component.
#[cfg_attr(not(windows), allow(dead_code))]
struct StorePackageMeta<'a> {
    full_name: &'a str,
    location: Option<&'a Path>,
    is_framework: bool,
    is_resource_package: bool,
    non_removable: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_family_or_child(family: &str, root: &str) -> bool {
    family
        .strip_prefix(root)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

/// True if a Store / MSIX package should be listed as user-removable in
/// Installed apps. Frameworks, resource packages, inbox components under
/// `windir` (such as `SystemApps`), and non-removable system packages return
/// `false` so Installed apps hides them while `leftovers::known_apps()` still
/// keeps them for leftover ownership protection.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_removable_store_package(meta: &StorePackageMeta<'_>, windir: Option<&Path>) -> bool {
    if meta.is_framework || meta.is_resource_package || meta.non_removable {
        return false;
    }
    if let (Some(loc), Some(win)) = (meta.location, windir) {
        if is_within(loc, win) {
            return false;
        }
    }
    let mut parts = meta.full_name.split('_');
    let family = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    if family.is_empty() {
        return false;
    }
    // MSIX PackageFullName format: Name_Version_Architecture_ResourceId_PublisherId.
    // Resource packages (scale, language, DX feature level) and bundle resource
    // stubs (`~`) have a non-empty ResourceId; main app packages leave it empty.
    let resource_id = parts.nth(2);
    if resource_id.is_some_and(|r| !r.is_empty()) && parts.next().is_some() {
        return false;
    }
    const FRAMEWORK_PREFIXES: &[&str] = &[
        "microsoft.vclibs",
        "microsoft.net.native",
        "microsoft.ui.xaml",
        "microsoft.windowsappruntime",
        "microsoft.winjs",
        "microsoft.vcrtforwarders",
        "microsoft.services.store.engagement",
        "microsoft.advertising.xaml",
        "microsoft.directxruntime",
        "microsoft.widgetsplatformruntime",
    ];
    if FRAMEWORK_PREFIXES
        .iter()
        .any(|p| is_family_or_child(&family, p))
        || family.starts_with("microsoft.languageexperiencepack")
    {
        return false;
    }
    if family.starts_with("windows.") || family.starts_with("microsoftwindows.client.") {
        return false;
    }
    const NON_REMOVABLE_SYSTEM: &[&str] = &[
        "microsoftwindows.undockeddevkit",
        "microsoft.windowsstore",
        "microsoft.storepurchaseapp",
        "microsoft.desktopappinstaller",
        "microsoft.sechealthui",
        "microsoft.windows.sechealthui",
        "microsoft.aad.brokerplugin",
        "microsoft.accountscontrol",
        "microsoft.asynctextservice",
        "microsoft.bioenrollment",
        "microsoft.creddialoghost",
        "microsoft.ecapp",
        "microsoft.lockapp",
        "microsoft.win32webviewhost",
        "microsoft.windows.shellexperiencehost",
        "microsoft.windows.startmenuexperiencehost",
        "microsoft.windows.search",
        "microsoft.windows.cloudexperiencehost",
        "microsoft.windows.contentdeliverymanager",
        "microsoft.windows.oobenetworkcaptiveportal",
        "microsoft.windows.oobenetworkconnectionflow",
        "microsoft.windows.parentalcontrols",
        "microsoft.windows.peopleexperiencehost",
        "microsoft.windows.apprep.chxapp",
        "microsoft.windows.assignedaccesslockapp",
        "microsoft.windows.callingshellapp",
        "microsoft.windows.capturepicker",
        "microsoft.windows.pinningconfirmationdialog",
        "microsoft.windows.xgpuejectdialog",
        "microsoft.applicationcompatibilityenhancements",
        "microsoft.winget.source",
        "microsoft.xboxidentityprovider",
        "microsoft.xboxgamecallableui",
        "microsoft.microsoftedge",
        "microsoft.microsoftedgedevtoolsclient",
        "1527c705-839a-4832-9118-54d4bd6a0c89",
        "c5e2524a-ea46-4f67-841f-6a9465d9d515",
        "e2a4f912-2574-4a75-9bb0-0d023378592b",
        "f46d4000-fd22-4db4-ac8e-4e1ddde828fe",
    ];
    !NON_REMOVABLE_SYSTEM.contains(&family.as_str())
}

/// Resolves a Store package's `DisplayName`, invoking `resolve_indirect` when
/// it starts with `@`, and falling back to `id_name` only when `display` is
/// empty or indirect resolution fails or yields an empty / still-indirect name.
#[cfg_attr(not(windows), allow(dead_code))]
fn resolve_store_display_name(
    display: &str,
    id_name: &str,
    resolve_indirect: impl FnOnce(&str) -> Option<String>,
) -> String {
    let trimmed = display.trim();
    if trimmed.is_empty() {
        return id_name.to_string();
    }
    if trimmed.starts_with('@') {
        if let Some(resolved) = resolve_indirect(trimmed) {
            let resolved = resolved.trim();
            if !resolved.is_empty() && !resolved.starts_with('@') {
                return resolved.to_string();
            }
        }
        return id_name.to_string();
    }
    trimmed.to_string()
}

/// Inserts a Store package into `out`, keeping one entry per app name in O(1)
/// time via `index` (keyed by lowercase ASCII app name) and letting a
/// `removable: true` package replace an earlier `removable: false` entry
/// (e.g. a resource package enumerated before the main app package).
#[cfg_attr(not(windows), allow(dead_code))]
fn push_store_app(
    out: &mut Vec<InstalledApp>,
    index: &mut std::collections::HashMap<String, usize>,
    app: InstalledApp,
) {
    let key = app.name.to_ascii_lowercase();
    if let Some(&idx) = index.get(&key) {
        if app.removable && !out[idx].removable {
            out[idx] = app;
        }
        return;
    }
    index.insert(key, out.len());
    out.push(app);
}

/// Raw registry metadata for a single Store / MSIX package, separated from
/// `winreg` reads so filtering, indirect display-name resolution, and
/// deduplication can be tested cross-platform.
#[cfg_attr(not(windows), allow(dead_code))]
#[cfg_attr(test, derive(Clone))]
struct StorePackageRecord {
    full_name: String,
    display_name: String,
    location: Option<PathBuf>,
    is_framework: bool,
    is_resource_package: bool,
    non_removable: bool,
}

#[cfg(any(windows, test))]
fn clean_path(s: &str) -> Option<PathBuf> {
    let t = s.trim().trim_matches('"').trim();
    (t.len() > 3).then(|| PathBuf::from(t))
}

/// The directory of the executable in a command line like
/// `"C:\Program Files\Foo\uninst.exe" /S` or `C:\Foo\app.exe,0`.
#[cfg(any(windows, test))]
fn exe_dir(cmd: &str) -> Option<PathBuf> {
    let cmd = cmd.trim();
    let exe = if let Some(rest) = cmd.strip_prefix('"') {
        rest.split('"').next()?
    } else {
        let end = cmd
            .as_bytes()
            .windows(4)
            .position(|w| w.eq_ignore_ascii_case(b".exe"))
            .map_or(cmd.len(), |i| i + 4);
        &cmd[..end]
    };
    let exe = exe.split(',').next()?;
    let lower = exe.to_lowercase();
    // msiexec / rundll32 live in System32 and say nothing about the app.
    if lower.contains("\\windows\\") || !lower.contains(":\\") {
        return None;
    }
    #[cfg(windows)]
    {
        Path::new(exe)
            .parent()
            .map(Path::to_path_buf)
            .filter(|d| d.as_os_str().len() > 3)
    }
    #[cfg(not(windows))]
    {
        let trimmed = exe.trim_end_matches(['\\', '/']);
        let idx = trimmed.rfind(['\\', '/'])?;
        let dir = &trimmed[..idx];
        (dir.len() > 3).then(|| PathBuf::from(dir))
    }
}

/// Resolves an app's install location from `InstallLocation`, falling back to
/// the already-read `UninstallString` value and querying `DisplayIcon` only if
/// both fail.
#[cfg(any(windows, test))]
fn resolve_install_location(
    install_location: &str,
    uninstall: &str,
    read_display_icon: impl FnOnce() -> String,
) -> Option<PathBuf> {
    clean_path(install_location)
        .or_else(|| exe_dir(uninstall))
        .or_else(|| {
            let icon = read_display_icon();
            exe_dir(&icon)
        })
}

/// Filters, resolves display names for, and deduplicates Store / MSIX packages.
///
/// Removability and package-family deduplication run first in canonical order,
/// then indirect display-name lookups (`SHLoadIndirectString`) run in parallel
/// only for unique removable packages, and finally `push_store_app` merges
/// results in the same canonical order.
#[cfg(test)]
fn collect_store_apps(
    packages: impl IntoIterator<Item = StorePackageRecord>,
    windir: Option<&Path>,
    resolve_indirect: impl Fn(&str) -> Option<String> + Sync,
) -> Vec<InstalledApp> {
    let cancel = AtomicBool::new(false);
    collect_store_apps_cancellable(packages, windir, resolve_indirect, &cancel)
}

#[cfg(any(windows, test))]
struct StagedStorePackage {
    publisher: String,
    id_name: String,
    display_name: String,
    location: Option<PathBuf>,
    removable: bool,
}

#[cfg(any(windows, test))]
fn collect_store_apps_cancellable(
    packages: impl IntoIterator<Item = StorePackageRecord>,
    windir: Option<&Path>,
    resolve_indirect: impl Fn(&str) -> Option<String> + Sync,
    cancel: &AtomicBool,
) -> Vec<InstalledApp> {
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let mut seen_removable_families: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let mut staged: Vec<StagedStorePackage> = Vec::new();

    for pkg in packages {
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let Some((publisher, id_name)) = crate::leftovers::package_names(&pkg.full_name) else {
            continue;
        };
        let removable = is_removable_store_package(
            &StorePackageMeta {
                full_name: &pkg.full_name,
                location: pkg.location.as_deref(),
                is_framework: pkg.is_framework,
                is_resource_package: pkg.is_resource_package,
                non_removable: pkg.non_removable,
            },
            windir,
        );
        if removable {
            let family = pkg
                .full_name
                .split('_')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if !seen_removable_families.insert(family) {
                continue;
            }
        }
        staged.push(StagedStorePackage {
            publisher,
            id_name,
            display_name: pkg.display_name,
            location: pkg.location,
            removable,
        });
    }

    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }

    let resolved: Vec<InstalledApp> = staged
        .into_par_iter()
        .map(|entry| {
            let name = if entry.removable && !cancel.load(Ordering::Relaxed) {
                resolve_store_display_name(&entry.display_name, &entry.id_name, &resolve_indirect)
            } else {
                resolve_store_display_name(&entry.display_name, &entry.id_name, |_| None)
            };
            InstalledApp {
                name,
                publisher: entry.publisher,
                location: entry.location,
                source: AppSource::Store,
                entry: None,
                removable: entry.removable,
            }
        })
        .collect();

    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }

    let mut out: Vec<InstalledApp> = Vec::with_capacity(resolved.len());
    let mut seen_names: std::collections::HashMap<String, usize> =
        std::collections::HashMap::with_capacity(resolved.len());
    for app in resolved {
        push_store_app(&mut out, &mut seen_names, app);
    }
    out
}

/// Well-known folders, read from the environment Windows sets for every process
/// and (on Windows) `SHGetKnownFolderPath` for redirected personal folders.
#[derive(Clone, Debug, Default)]
pub struct KnownDirs {
    pub local_appdata: Option<PathBuf>,
    pub locallow_appdata: Option<PathBuf>,
    pub appdata: Option<PathBuf>,
    pub programdata: Option<PathBuf>,
    pub program_files: Option<PathBuf>,
    pub program_files_x86: Option<PathBuf>,
    pub windir: Option<PathBuf>,
    pub temp: Option<PathBuf>,
    pub userprofile: Option<PathBuf>,
    pub downloads: Option<PathBuf>,
    pub desktop: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    pub pictures: Option<PathBuf>,
    pub videos: Option<PathBuf>,
    pub music: Option<PathBuf>,
}

#[cfg(windows)]
fn known_folder_path(id: &windows_core::GUID) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DONT_VERIFY};

    let pwstr = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None).ok()? };
    if pwstr.is_null() {
        return None;
    }
    let path = unsafe {
        let os = std::ffi::OsString::from_wide(pwstr.as_wide());
        CoTaskMemFree(Some(pwstr.0 as *const _));
        PathBuf::from(os)
    };
    (!path.as_os_str().is_empty()).then_some(path)
}

impl KnownDirs {
    /// Known folders derived strictly from process environment variables and
    /// `USERPROFILE` subpath fallbacks, without any Windows Shell calls.
    pub fn from_env_vars() -> Self {
        let get = |k: &str| {
            std::env::var_os(k)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let local_appdata = get("LOCALAPPDATA");
        let userprofile = get("USERPROFILE");
        let locallow_appdata = userprofile
            .as_ref()
            .map(|p| p.join("AppData").join("LocalLow"))
            .or_else(|| {
                local_appdata
                    .as_ref()
                    .and_then(|p| p.parent().map(|a| a.join("LocalLow")))
            });
        let profile_sub = |sub: &str| userprofile.as_ref().map(|p| p.join(sub));
        KnownDirs {
            local_appdata,
            locallow_appdata,
            appdata: get("APPDATA"),
            programdata: get("ProgramData").or_else(|| get("PROGRAMDATA")),
            program_files: get("ProgramFiles").or_else(|| get("PROGRAMFILES")),
            program_files_x86: get("ProgramFiles(x86)").or_else(|| get("PROGRAMFILES(X86)")),
            windir: get("SystemRoot").or_else(|| get("windir")),
            temp: get("TEMP").or_else(|| get("TMP")),
            downloads: profile_sub("Downloads"),
            desktop: profile_sub("Desktop"),
            documents: profile_sub("Documents"),
            pictures: profile_sub("Pictures"),
            videos: profile_sub("Videos"),
            music: profile_sub("Music"),
            userprofile,
        }
    }

    pub fn from_env() -> Self {
        #[cfg(windows)]
        let mut dirs = Self::from_env_vars();
        #[cfg(not(windows))]
        let dirs = Self::from_env_vars();
        #[cfg(windows)]
        {
            use windows::Win32::UI::Shell::{
                FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music,
                FOLDERID_Pictures, FOLDERID_Videos,
            };
            dirs.downloads = known_folder_path(&FOLDERID_Downloads).or(dirs.downloads);
            dirs.desktop = known_folder_path(&FOLDERID_Desktop).or(dirs.desktop);
            dirs.documents = known_folder_path(&FOLDERID_Documents).or(dirs.documents);
            dirs.pictures = known_folder_path(&FOLDERID_Pictures).or(dirs.pictures);
            dirs.videos = known_folder_path(&FOLDERID_Videos).or(dirs.videos);
            dirs.music = known_folder_path(&FOLDERID_Music).or(dirs.music);
        }
        dirs
    }

    /// The same folders, keeping only those on one of `roots`. Folders
    /// anywhere else (a USB or network drive, or a `\\server\share` path,
    /// e.g. a redirected AppData or personal folder) are left out, so nothing
    /// there is listed before the user opts in to that drive (decision 7).
    pub fn only_on(&self, roots: &[PathBuf]) -> KnownDirs {
        let keep =
            |p: &Option<PathBuf>| p.clone().filter(|p| roots.iter().any(|r| is_within(p, r)));
        KnownDirs {
            local_appdata: keep(&self.local_appdata),
            locallow_appdata: keep(&self.locallow_appdata),
            appdata: keep(&self.appdata),
            programdata: keep(&self.programdata),
            program_files: keep(&self.program_files),
            program_files_x86: keep(&self.program_files_x86),
            windir: keep(&self.windir),
            temp: keep(&self.temp),
            userprofile: keep(&self.userprofile),
            downloads: keep(&self.downloads),
            desktop: keep(&self.desktop),
            documents: keep(&self.documents),
            pictures: keep(&self.pictures),
            videos: keep(&self.videos),
            music: keep(&self.music),
        }
    }

    /// Folders that are on none of `roots`, with the name a user knows them
    /// by. Mopper never reads these: there is no drive to opt in to (e.g. a
    /// redirected AppData on a `\\server\share` path with no drive letter).
    pub fn outside(&self, roots: &[PathBuf]) -> Vec<(&'static str, PathBuf)> {
        [
            ("AppData\\Local", &self.local_appdata),
            ("AppData\\LocalLow", &self.locallow_appdata),
            ("AppData\\Roaming", &self.appdata),
            ("ProgramData", &self.programdata),
            ("Program Files", &self.program_files),
            ("Program Files (x86)", &self.program_files_x86),
            ("Windows", &self.windir),
            ("Temp", &self.temp),
            ("your user folder", &self.userprofile),
        ]
        .into_iter()
        .filter_map(|(name, p)| {
            p.clone()
                .filter(|p| !roots.iter().any(|r| is_within(p, r)))
                .map(|p| (name, p))
        })
        .collect()
    }

    pub fn is_empty(&self) -> bool {
        [
            &self.local_appdata,
            &self.locallow_appdata,
            &self.appdata,
            &self.programdata,
            &self.program_files,
            &self.program_files_x86,
            &self.windir,
            &self.temp,
            &self.userprofile,
            &self.downloads,
            &self.desktop,
            &self.documents,
            &self.pictures,
            &self.videos,
            &self.music,
        ]
        .iter()
        .all(|p| p.is_none())
    }

    /// Expand a `%NAME%` prefix used in the rule catalog.
    pub fn expand(&self, var: &str) -> Option<&Path> {
        let p = match var {
            "LOCALAPPDATA" => &self.local_appdata,
            "LOCALAPPDATALOW" => &self.locallow_appdata,
            "APPDATA" => &self.appdata,
            "PROGRAMDATA" => &self.programdata,
            "PROGRAMFILES" => &self.program_files,
            "PROGRAMFILES(X86)" => &self.program_files_x86,
            "WINDIR" => &self.windir,
            "TEMP" => &self.temp,
            "USERPROFILE" => &self.userprofile,
            _ => &None,
        };
        p.as_deref()
    }

    /// Replaces the longest matching known-folder prefix with a generic
    /// `%TOKEN%` (e.g. `%LOCALAPPDATA%`, `%APPDATA%`, `%USERPROFILE%`),
    /// matching case-insensitively on whole path-segment boundaries. Any
    /// unmatched UNC path (`\\server\share`) is replaced with `<redacted-path>`.
    pub fn redact_path(&self, path: &Path) -> String {
        let raw = path.to_string_lossy();
        let trimmed = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        let is_unc = raw.starts_with(r"\\?\UNC\")
            || raw.starts_with(r"\\?\unc\")
            || (!raw.starts_with(r"\\?\") && (raw.starts_with(r"\\") || raw.starts_with("//")));
        let sep = if trimmed.contains('\\') || !trimmed.contains('/') {
            '\\'
        } else {
            '/'
        };
        let path_segs = path_segments(trimmed);

        let mut candidates: Vec<(&str, Vec<String>, usize)> = [
            ("%TEMP%", &self.temp),
            ("%LOCALAPPDATA%", &self.local_appdata),
            ("%LOCALAPPDATALOW%", &self.locallow_appdata),
            ("%APPDATA%", &self.appdata),
            ("%USERPROFILE%", &self.userprofile),
            ("%PROGRAMDATA%", &self.programdata),
            ("%PROGRAMFILES(X86)%", &self.program_files_x86),
            ("%PROGRAMFILES%", &self.program_files),
            ("%WINDIR%", &self.windir),
        ]
        .into_iter()
        .filter_map(|(token, dir)| {
            let dir = dir.as_deref()?;
            let dir_str = dir.to_string_lossy();
            let dir_trimmed = dir_str.strip_prefix(r"\\?\").unwrap_or(&dir_str);
            let segs: Vec<String> = path_segments(dir_trimmed)
                .into_iter()
                .map(str::to_lowercase)
                .collect();
            if segs.is_empty() {
                return None;
            }
            Some((token, segs, norm(dir).len()))
        })
        .collect();

        candidates.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| b.2.cmp(&a.2)));

        let path_segs_lower: Vec<String> = path_segs.iter().map(|s| s.to_lowercase()).collect();
        for (token, prefix_segs, _) in candidates {
            if path_segs_lower.len() >= prefix_segs.len()
                && path_segs_lower[..prefix_segs.len()] == prefix_segs[..]
            {
                let rest = &path_segs[prefix_segs.len()..];
                if rest.is_empty() {
                    return token.to_string();
                }
                return format!("{token}{sep}{}", rest.join(&sep.to_string()));
            }
        }

        if is_unc {
            return "<redacted-path>".to_string();
        }
        raw.into_owned()
    }
}

/// Splits a path string into non-empty path segments on `/` and `\`.
fn path_segments(s: &str) -> Vec<&str> {
    s.split(['\\', '/']).filter(|seg| !seg.is_empty()).collect()
}

/// Lowercased path string with `/` normalised to `\`, for case-insensitive
/// prefix comparisons the way Windows does them.
pub fn norm(p: &Path) -> String {
    let mut s = p.to_string_lossy().to_lowercase().replace('/', "\\");
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    s
}

/// True if normalized `child` is normalized `parent` or inside it.
/// Both inputs must come from [`norm`].
pub fn is_within_norm(child: &str, parent: &str) -> bool {
    child == parent
        || (child.starts_with(parent)
            && (parent.ends_with('\\') || child[parent.len()..].starts_with('\\')))
}

/// True if `child` is `parent` or inside it (case-insensitive).
pub fn is_within(child: &Path, parent: &Path) -> bool {
    is_within_norm(&norm(child), &norm(parent))
}

// --------------------------------------------------- link & pin safety --

/// Why a folder path didn't pass [`check_chain`].
#[derive(Debug)]
pub enum ChainError {
    /// A component on the path is a junction or symbolic link.
    Linked,
    /// A component doesn't exist.
    NotFound,
    /// A component exists, but isn't a folder.
    NotDir,
    /// The path contains `.` or `..` components.
    Invalid,
    /// Another OS error while inspecting a component.
    Io(std::io::Error),
}

#[cfg(windows)]
pub fn is_reparse(m: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    m.file_type().is_symlink() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
pub fn is_reparse(m: &std::fs::Metadata) -> bool {
    m.file_type().is_symlink()
}

/// `p` is written with plain names only (no `.` or `..`), and every folder on
/// the way to it, from the drive down, is a real folder and not a link. This
/// includes %LOCALAPPDATA% itself: if it is redirected, Mopper refuses.
pub fn check_chain(p: &Path) -> Result<(), ChainError> {
    check_chain_with(p, is_reparse)
}

/// Like [`check_chain`], but refuses only junctions and symbolic links
/// (name-surrogate reparse points), not cloud placeholders such as OneDrive
/// Files On-Demand folders. This is the same test the scan uses to decide
/// what is a link, so the elevated helper can measure every folder the scan
/// found. Read-only callers only: cleanup keeps the stricter [`check_chain`].
#[cfg(any(windows, test))]
pub fn check_link_chain(p: &Path) -> Result<(), ChainError> {
    check_chain_with(p, |m| m.file_type().is_symlink())
}

fn check_chain_with(p: &Path, linked: fn(&std::fs::Metadata) -> bool) -> Result<(), ChainError> {
    use std::path::Component;
    let mut cur = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => cur.push(c.as_os_str()),
            Component::Normal(n) => {
                cur.push(n);
                match std::fs::symlink_metadata(&cur) {
                    Ok(m) if linked(&m) => return Err(ChainError::Linked),
                    Ok(m) if m.file_type().is_dir() => {}
                    Ok(_) => return Err(ChainError::NotDir),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return Err(ChainError::NotFound)
                    }
                    Err(e) => return Err(ChainError::Io(e)),
                }
            }
            Component::CurDir | Component::ParentDir => return Err(ChainError::Invalid),
        }
    }
    Ok(())
}

/// A folder in its own right, not a junction or symbolic link.
#[cfg(not(windows))]
fn real_folder(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_dir() && !is_reparse(&m))
}

/// An open folder handle (Windows); nothing on other systems.
#[cfg(windows)]
pub type Held = std::fs::File;
#[cfg(not(windows))]
#[derive(Debug)]
pub struct Held;

/// Why a folder couldn't be held.
#[derive(Debug)]
pub enum PinError {
    /// Windows wouldn't open it (missing, or access refused).
    Open(std::io::Error),
    /// It isn't where, or what, it was: moved, replaced, or a link.
    Moved,
}

/// Opens the folder without following links and without letting anyone
/// delete or rename it while the handle is open, then asks Windows where the
/// open folder really is. Fails with [`PinError::Moved`] if it isn't exactly `dir`.
#[cfg(windows)]
pub fn pin(dir: &Path) -> Result<Held, PinError> {
    pin_with(dir, true)
}

/// Like [`pin`], but accepts a folder that is a cloud placeholder (a reparse
/// point that is not a junction or symbolic link), for read-only measuring.
/// Junctions and links are still refused, and the open folder must still be
/// exactly `dir`.
#[cfg(windows)]
pub fn pin_no_links(dir: &Path) -> Result<Held, PinError> {
    pin_with(dir, false)
}

#[cfg(windows)]
fn pin_with(dir: &Path, refuse_any_reparse: bool) -> Result<Held, PinError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    const FILE_LIST_DIRECTORY: u32 = 0x1;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_WRITE: u32 = 0x2;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let h = std::fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)
        .map_err(PinError::Open)?;
    let m = h.metadata().map_err(PinError::Open)?;
    // std reports `is_symlink` only for name-surrogate reparse tags
    // (junctions and symbolic links), not for cloud placeholders.
    let refused = if refuse_any_reparse {
        m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    } else {
        m.file_type().is_symlink()
    };
    if !m.is_dir() || refused {
        return Err(PinError::Moved);
    }
    let real = final_path(h.as_raw_handle()).ok_or(PinError::Moved)?;
    if norm(&real) == norm(&long_path(dir)) {
        Ok(h)
    } else {
        Err(PinError::Moved)
    }
}

/// Development fallback (Linux): same as [`pin`].
#[cfg(all(not(windows), test))]
pub fn pin_no_links(dir: &Path) -> Result<Held, PinError> {
    pin(dir)
}

/// Development fallback (Linux): the folder resolves to itself, with no link
/// anywhere on the way. Nothing is held open.
#[cfg(not(windows))]
pub fn pin(dir: &Path) -> Result<Held, PinError> {
    let real = std::fs::canonicalize(dir).map_err(PinError::Open)?;
    if real_folder(dir) && norm(&real) == norm(dir) {
        Ok(Held)
    } else {
        Err(PinError::Moved)
    }
}

/// Where an open handle really is, every junction and link resolved.
#[cfg(windows)]
pub fn final_path(h: std::os::windows::io::RawHandle) -> Option<PathBuf> {
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut buf = vec![0u16; 1024];
    // FILE_NAME_NORMALIZED | VOLUME_NAME_DOS = 0.
    let n = unsafe { GetFinalPathNameByHandleW(h as _, buf.as_mut_ptr(), buf.len() as u32, 0) }
        as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    let s = String::from_utf16_lossy(&buf[..n]);
    let s = match s.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => s.strip_prefix(r"\\?\").unwrap_or(&s).to_string(),
    };
    Some(PathBuf::from(s))
}

/// `p` with any 8.3 short names (e.g. RUNNER~1) written out in full.
#[cfg(windows)]
pub fn long_path(p: &Path) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
    let w = wide(p);
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetLongPathNameW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return p.to_path_buf();
    }
    PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]))
}

/// File metadata read from an open Win32 handle without following links.
#[cfg(windows)]
pub(crate) struct HandleInfo {
    pub(crate) is_dir: bool,
    pub(crate) is_reparse: bool,
    pub(crate) is_cloud: bool,
    pub(crate) size: u64,
    pub(crate) mtime: u64,
    pub(crate) ctime: u64,
    pub(crate) links: u32,
}

/// Opens `path` without following reparse points, optionally with `FILE_FLAG_BACKUP_SEMANTICS`.
#[cfg(windows)]
pub(crate) fn open_no_follow(
    path: &Path,
    access: u32,
    share: u32,
    backup_semantics: bool,
) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let flags = FILE_FLAG_OPEN_REPARSE_POINT
        | if backup_semantics {
            FILE_FLAG_BACKUP_SEMANTICS
        } else {
            0
        };
    std::fs::OpenOptions::new()
        .access_mode(access)
        .share_mode(share)
        .custom_flags(flags)
        .open(path)
}

/// Reads file attributes, size, timestamps, and link count from an open handle.
#[cfg(windows)]
pub(crate) fn file_info_by_handle(
    h: std::os::windows::io::RawHandle,
) -> std::io::Result<HandleInfo> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT,
    };
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(h as _, &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let a = info.dwFileAttributes;
    let unix = |t: windows_sys::Win32::Foundation::FILETIME| {
        crate::walk::filetime_to_unix(((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64)
    };
    Ok(HandleInfo {
        is_dir: a & FILE_ATTRIBUTE_DIRECTORY != 0,
        is_reparse: a & FILE_ATTRIBUTE_REPARSE_POINT != 0,
        is_cloud: a
            & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
                | FILE_ATTRIBUTE_RECALL_ON_OPEN
                | FILE_ATTRIBUTE_OFFLINE)
            != 0,
        size: ((info.nFileSizeHigh as u64) << 32) | info.nFileSizeLow as u64,
        mtime: unix(info.ftLastWriteTime),
        ctime: unix(info.ftCreationTime),
        links: info.nNumberOfLinks,
    })
}

/// Returns true when `h` still resolves to `dir\name` (with 8.3 names expanded).
#[cfg(windows)]
pub(crate) fn matches_final_path(
    h: std::os::windows::io::RawHandle,
    dir: &Path,
    name: &str,
) -> bool {
    matches!(final_path(h), Some(real) if norm(&real) == norm(&long_path(dir).join(name)))
}

/// Marks an open handle for POSIX-style deletion, falling back to
/// `FileDispositionInfo` on OS errors 1, 50, or 87.
#[cfg(windows)]
pub(crate) fn delete_by_handle(h: std::os::windows::io::RawHandle) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        FileDispositionInfo, FileDispositionInfoEx, SetFileInformationByHandle,
        FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO,
        FILE_DISPOSITION_INFO_EX,
    };
    let ex = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    };
    let ok = unsafe {
        SetFileInformationByHandle(
            h as _,
            FileDispositionInfoEx,
            &ex as *const _ as *const _,
            std::mem::size_of_val(&ex) as u32,
        )
    };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(1 | 50 | 87)) {
            return Err(err);
        }
        let old = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        let ok = unsafe {
            SetFileInformationByHandle(
                h as _,
                FileDispositionInfo,
                &old as *const _ as *const _,
                std::mem::size_of_val(&old) as u32,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

// ------------------------------------------------- drive classification --

/// Storage bus types Windows reports (`STORAGE_BUS_TYPE`, ntddstor.h).
pub mod bus {
    pub const UNKNOWN: i32 = 0;
    pub const SCSI: i32 = 1;
    pub const ATAPI: i32 = 2;
    pub const ATA: i32 = 3;
    pub const IEEE1394: i32 = 4;
    pub const SSA: i32 = 5;
    pub const FIBRE: i32 = 6;
    pub const USB: i32 = 7;
    pub const RAID: i32 = 8;
    pub const ISCSI: i32 = 9;
    pub const SAS: i32 = 10;
    pub const SATA: i32 = 11;
    pub const SD: i32 = 12;
    pub const MMC: i32 = 13;
    pub const VIRTUAL: i32 = 14;
    pub const FILE_BACKED_VIRTUAL: i32 = 15;
    pub const SPACES: i32 = 16;
    pub const NVME: i32 = 17;
    pub const SCM: i32 = 18;
    pub const UFS: i32 = 19;
}

/// The bus in plain words, for `--report`.
pub fn bus_name(bus_type: Option<i32>) -> &'static str {
    match bus_type {
        None => "bus not reported",
        Some(bus::SCSI) => "SCSI",
        Some(bus::ATAPI) => "ATAPI",
        Some(bus::ATA) => "ATA",
        Some(bus::IEEE1394) => "FireWire",
        Some(bus::SSA) => "SSA",
        Some(bus::FIBRE) => "Fibre Channel",
        Some(bus::USB) => "USB",
        Some(bus::RAID) => "RAID",
        Some(bus::ISCSI) => "iSCSI",
        Some(bus::SAS) => "SAS",
        Some(bus::SATA) => "SATA",
        Some(bus::SD) => "SD",
        Some(bus::MMC) => "MMC",
        Some(bus::VIRTUAL) => "virtual disk",
        Some(bus::FILE_BACKED_VIRTUAL) => "disk image file (VHD)",
        Some(bus::SPACES) => "Storage Spaces",
        Some(bus::NVME) => "NVMe",
        Some(bus::SCM) => "storage-class memory",
        Some(bus::UFS) => "UFS",
        Some(bus::UNKNOWN) => "unknown bus",
        Some(_) => "a bus this build doesn't know",
    }
}

/// What a drive Windows calls "fixed" really is. Only internal drives are
/// scanned without asking (decision 7), so anything Mopper can't place
/// waits for the user:
///
/// Only buses that sit inside the PC count as internal; everything else,
/// including anything Windows reports that Mopper doesn't recognise, waits:
///
/// * SATA, ATA, ATAPI, SAS, SCSI, SSA, RAID, Storage Spaces, storage-class
///   memory, UFS and a virtual machine's own disks are internal. Hot-plug is
///   not used for them: many PCs mark every SATA port hot-pluggable.
/// * NVMe is internal only when Windows says the device can't be unplugged
///   while running. Thunderbolt and USB4 enclosures report that they can,
///   and so may an internal NVMe in a hot-plug slot; those wait.
/// * USB, SD, MMC and FireWire are external and wait.
/// * iSCSI and Fibre Channel disks live on a storage network, and a disk
///   image (VHD) can be a file on any drive or share; they wait.
/// * "Unknown", no answer at all, or a bus newer than this list: waits.
/// * The drive Windows runs from is always scanned ("C: first"), whatever
///   its bus, even when Windows itself was started from a USB drive.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn fixed_disk_kind(
    bus_type: Option<i32>,
    device_hotplug: Option<bool>,
    system: bool,
) -> DriveKind {
    use bus::*;
    if system {
        return DriveKind::Internal;
    }
    match bus_type {
        Some(SATA | ATA | ATAPI | SAS | SCSI | SSA | RAID | SPACES | SCM | UFS | VIRTUAL) => {
            DriveKind::Internal
        }
        Some(NVME) if device_hotplug == Some(false) => DriveKind::Internal,
        _ => DriveKind::Removable,
    }
}

// ---------------------------------------------------------------- Windows --

#[cfg(windows)]
mod win {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::Ioctl::*;
    use windows_sys::Win32::System::IO::DeviceIoControl;

    pub(crate) fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain(Some(0)).collect()
    }

    /// Mopper's own window, if it is in front (it is: the user just clicked
    /// in it), so Windows puts the prompt over it.
    pub(crate) fn own_window() -> HWND {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId,
        };
        unsafe {
            let w = GetForegroundWindow();
            let mut pid = 0u32;
            if !w.is_null()
                && GetWindowThreadProcessId(w, &mut pid) != 0
                && pid == std::process::id()
            {
                w
            } else {
                std::ptr::null_mut()
            }
        }
    }

    /// Holds a single-threaded COM apartment open on the calling thread and
    /// uninitializes it on drop (including panic unwind). `!Send` because COM
    /// apartments are thread-affine.
    pub(crate) struct ComSta {
        _not_send: std::marker::PhantomData<*const ()>,
    }

    impl ComSta {
        pub(crate) fn try_init() -> Result<ComSta, windows::core::HRESULT> {
            use windows::Win32::System::Com::{
                CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
            };
            let hr =
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            if hr.is_ok() {
                Ok(ComSta {
                    _not_send: std::marker::PhantomData,
                })
            } else {
                Err(hr)
            }
        }
    }

    impl Drop for ComSta {
        fn drop(&mut self) {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }

    fn query_win_dir(f: unsafe extern "system" fn(*mut u16, u32) -> u32) -> Option<String> {
        use std::os::windows::ffi::OsStringExt;
        let mut buf = vec![0u16; 260];
        let mut n = unsafe { f(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n == 0 {
            return None;
        }
        if n >= buf.len() {
            buf.resize(n + 1, 0);
            n = unsafe { f(buf.as_mut_ptr(), buf.len() as u32) } as usize;
            if n == 0 || n >= buf.len() {
                return None;
            }
        }
        let os = std::ffi::OsString::from_wide(&buf[..n]);
        let s = os.to_string_lossy().into_owned();
        (!s.is_empty()).then_some(s)
    }

    /// The Windows directory reported by `GetWindowsDirectoryW` (e.g. `C:\Windows`).
    pub(super) fn windows_dir() -> Result<String, String> {
        use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
        query_win_dir(GetWindowsDirectoryW)
            .ok_or_else(|| "Windows didn't say where it is installed".to_string())
    }

    /// The System32 directory reported by `GetSystemDirectoryW` (e.g. `C:\Windows\System32`).
    pub(super) fn system_dir() -> Result<String, String> {
        use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
        query_win_dir(GetSystemDirectoryW)
            .ok_or_else(|| "Windows didn't say where its System32 folder is".to_string())
    }

    /// Resolves a built-in Windows binary strictly under the OS-reported
    /// Windows or System32 directory.
    pub(super) fn resolve_system_binary(root: SystemRoot, name: &str) -> Result<PathBuf, String> {
        let path = match root {
            SystemRoot::Windows => {
                resolve_system_binary_with(root, name, windows_dir().ok().as_deref(), None)?
            }
            SystemRoot::System32 => {
                resolve_system_binary_with(root, name, None, system_dir().ok().as_deref())?
            }
        };
        Ok(PathBuf::from(path))
    }

    /// Defense in depth at startup: enable permanent safe process search mode
    /// and remove the current working directory from the DLL search order.
    pub fn harden_process_search_paths() {
        use windows_sys::Win32::Storage::FileSystem::SetSearchPathMode;
        use windows_sys::Win32::System::LibraryLoader::SetDllDirectoryW;
        use windows_sys::Win32::System::WindowsProgramming::{
            BASE_SEARCH_PATH_ENABLE_SAFE_SEARCHMODE, BASE_SEARCH_PATH_PERMANENT,
        };
        let empty = [0u16];
        unsafe {
            SetSearchPathMode(BASE_SEARCH_PATH_ENABLE_SAFE_SEARCHMODE | BASE_SEARCH_PATH_PERMANENT);
            SetDllDirectoryW(empty.as_ptr());
        }
    }

    /// Attach to the parent console when a GUI subsystem binary is invoked
    /// interactively with a CLI flag such as `--version` or `--report`. Any
    /// stdout/stderr handle already redirected to a pipe or file is preserved,
    /// and failure (e.g. when launched from Explorer with no parent console) is
    /// ignored silently.
    pub fn attach_parent_console() {
        use windows_sys::Win32::System::Console::{
            AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
            STD_OUTPUT_HANDLE,
        };
        let missing = |h: HANDLE| h.is_null() || h == INVALID_HANDLE_VALUE;
        unsafe {
            let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
            let stderr = GetStdHandle(STD_ERROR_HANDLE);
            if missing(stdout) || missing(stderr) {
                let _ = AttachConsole(ATTACH_PARENT_PROCESS);
                if !missing(stdout) {
                    let _ = SetStdHandle(STD_OUTPUT_HANDLE, stdout);
                }
                if !missing(stderr) {
                    let _ = SetStdHandle(STD_ERROR_HANDLE, stderr);
                }
            }
        }
    }

    /// The drive's bus type and whether Windows says the device can be
    /// unplugged while running. Either is None when Windows wouldn't say.
    /// Reads device properties only, nothing on the drive itself.
    pub fn bus_info(letter: char) -> (Option<i32>, Option<bool>) {
        unsafe {
            let dev = wide(format!("\\\\.\\{letter}:"));
            let h = CreateFileW(
                dev.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if h == INVALID_HANDLE_VALUE {
                return (None, None);
            }
            let mut q: STORAGE_PROPERTY_QUERY = std::mem::zeroed();
            q.PropertyId = StorageDeviceProperty;
            q.QueryType = PropertyStandardQuery;
            let mut buf = [0u8; 1024];
            let mut ret = 0u32;
            let ok = DeviceIoControl(
                h,
                IOCTL_STORAGE_QUERY_PROPERTY,
                &q as *const _ as *const _,
                std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                buf.as_mut_ptr() as *mut _,
                buf.len() as u32,
                &mut ret,
                std::ptr::null_mut(),
            );
            let bus =
                if ok == 0 || (ret as usize) < std::mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
                    None
                } else {
                    Some((*(buf.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR)).BusType)
                };
            let mut hp: STORAGE_HOTPLUG_INFO = std::mem::zeroed();
            let ok = DeviceIoControl(
                h,
                IOCTL_STORAGE_GET_HOTPLUG_INFO,
                std::ptr::null(),
                0,
                &mut hp as *mut _ as *mut _,
                std::mem::size_of::<STORAGE_HOTPLUG_INFO>() as u32,
                &mut ret,
                std::ptr::null_mut(),
            );
            let hotplug = (ok != 0).then_some(hp.DeviceHotplug != 0);
            CloseHandle(h);
            (bus, hotplug)
        }
    }

    /// Bytes in the Recycle Bin on the drive at `root`. This lists the
    /// drive's `$Recycle.Bin`, so it runs for internal drives at start and
    /// for other drives only after the user clicks Scan (decision 7).
    pub fn recycle_bin(root: &Path) -> u64 {
        recycle_bin_bytes(&root.to_string_lossy())
    }

    fn recycle_bin_bytes(root: &str) -> u64 {
        use windows_sys::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};
        unsafe {
            let mut info: SHQUERYRBINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<SHQUERYRBINFO>() as u32;
            let r = wide(root);
            if SHQueryRecycleBinW(r.as_ptr(), &mut info) == 0 {
                info.i64Size.max(0) as u64
            } else {
                0
            }
        }
    }

    /// Free bytes on the volume holding `root`, as Explorer shows it.
    pub fn free_space(root: &Path) -> Option<u64> {
        let w = wide(root);
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) };
        (ok != 0).then_some(free)
    }

    /// Volume label, total bytes and free bytes for `root`, or `None` when
    /// the volume is unavailable (e.g. an empty card reader or offline share).
    pub fn drive_volume_info(root: &Path) -> Option<(String, u64, u64)> {
        let w = wide(root);
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) };
        if ok == 0 {
            return None;
        }
        let mut name = [0u16; 261];
        let mut label = String::new();
        let ok = unsafe {
            GetVolumeInformationW(
                w.as_ptr(),
                name.as_mut_ptr(),
                name.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        };
        if ok != 0 {
            let n = name.iter().position(|&c| c == 0).unwrap_or(0);
            label = String::from_utf16_lossy(&name[..n]);
        }
        Some((label, total, free))
    }

    fn is_system_drive(letter: char) -> bool {
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        sys.chars()
            .next()
            .is_some_and(|c| c.eq_ignore_ascii_case(&letter))
    }

    pub fn drives() -> Vec<Drive> {
        let mut out = Vec::new();
        let mask = unsafe { GetLogicalDrives() };
        for i in 0..26u32 {
            if mask & (1 << i) == 0 {
                continue;
            }
            let letter = (b'A' + i as u8) as char;
            let root = format!("{letter}:\\");
            let w = wide(&root);
            // GetDriveTypeW values (winbase.h).
            const REMOVABLE: u32 = 2;
            const FIXED: u32 = 3;
            const REMOTE: u32 = 4;
            let ty = unsafe { GetDriveTypeW(w.as_ptr()) };
            let (mut bus, mut hotplug) = (None, None);
            let kind = match ty {
                // External USB disks report as fixed; check the bus too. If
                // Windows won't say, only the system drive counts as internal:
                // any other drive waits for the user to opt in (decision 7).
                FIXED => {
                    (bus, hotplug) = bus_info(letter);
                    fixed_disk_kind(bus, hotplug, is_system_drive(letter))
                }
                REMOVABLE => DriveKind::Removable,
                REMOTE => DriveKind::Network,
                _ => DriveKind::Other,
            };
            if kind == DriveKind::Other {
                continue; // CD drives, RAM disks…
            }
            let root_path = PathBuf::from(root);
            // Mapped network shares defer volume space and label queries until
            // opt-in so offline shares never stall startup (decision 7).
            if kind == DriveKind::Network {
                out.push(Drive {
                    root: root_path,
                    label: String::new(),
                    kind,
                    total: 0,
                    free: 0,
                    recycle_bin: 0,
                    bus,
                    hotplug,
                });
                continue;
            }
            let Some((label, total, free)) = drive_volume_info(&root_path) else {
                continue; // empty card reader etc.
            };
            // Internal Recycle Bins are measured asynchronously on the scanner
            // thread pool; other drives' Recycle Bins wait for opt-in.
            out.push(Drive {
                root: root_path,
                label,
                kind,
                total,
                free,
                recycle_bin: 0,
                bus,
                hotplug,
            });
        }
        // C: (the system drive) first, as decided in question 7.
        let sys = std::env::var("SystemDrive")
            .unwrap_or_else(|_| "C:".into())
            .to_uppercase();
        out.sort_by_key(|d| !d.root.to_string_lossy().to_uppercase().starts_with(&sys));
        out
    }

    const UNINSTALL_ROOTS: [(bool, &str); 3] = [
        (true, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (
            true,
            r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            false,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
    ];

    fn read_uninstall_hive(machine: bool, path: &str, cancel: &AtomicBool) -> Vec<InstalledApp> {
        use winreg::enums::*;
        use winreg::RegKey;
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let hive = if machine {
            HKEY_LOCAL_MACHINE
        } else {
            HKEY_CURRENT_USER
        };
        let Ok(key) = RegKey::predef(hive).open_subkey_with_flags(path, KEY_READ) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for sub in key.enum_keys().flatten() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let Ok(k) = key.open_subkey_with_flags(&sub, KEY_READ) else {
                continue;
            };
            let name: String = k.get_value("DisplayName").unwrap_or_default();
            if name.trim().is_empty() {
                continue;
            }
            let publisher: String = k.get_value("Publisher").unwrap_or_default();
            let uninstall: String = k.get_value("UninstallString").unwrap_or_default();
            let num = |v: &str| k.get_value::<u32, _>(v).unwrap_or(0);
            let text = |v: &str| k.get_value::<String, _>(v).unwrap_or_default();
            // What Settings › Apps hides: system components, and updates
            // and patches listed under the app they belong to.
            let hidden = num("SystemComponent") == 1
                || !text("ParentKeyName").trim().is_empty()
                || ["update", "hotfix", "security update", "update rollup"]
                    .contains(&text("ReleaseType").trim().to_lowercase().as_str());
            let msi = num("WindowsInstaller") == 1 && is_product_code(&sub);
            let removable =
                !hidden && num("NoRemove") != 1 && (msi || !uninstall.trim().is_empty());
            let entry = Some(AppEntry {
                machine,
                key: format!("{path}\\{sub}"),
            });
            let loc: String = k.get_value("InstallLocation").unwrap_or_default();
            // Fall back to the folder holding the uninstaller (reusing `uninstall`)
            // or, only if that fails, the icon.
            let location = resolve_install_location(&loc, &uninstall, || {
                k.get_value("DisplayIcon").unwrap_or_default()
            });
            out.push(InstalledApp {
                name: name.trim().to_string(),
                publisher,
                location,
                source: AppSource::Programs,
                entry,
                removable,
            });
        }
        out
    }

    #[cfg(test)]
    pub fn installed_apps() -> Vec<InstalledApp> {
        let cancel = AtomicBool::new(false);
        installed_apps_cancellable(&cancel)
    }

    pub fn installed_apps_cancellable(cancel: &AtomicBool) -> Vec<InstalledApp> {
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let (hive_results, store) = rayon::join(
            || {
                UNINSTALL_ROOTS
                    .par_iter()
                    .map(|&(machine, path)| read_uninstall_hive(machine, path, cancel))
                    .collect::<Vec<_>>()
            },
            || store_apps_cancellable(cancel),
        );
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let total = hive_results.iter().map(Vec::len).sum::<usize>() + store.len();
        let mut out = Vec::with_capacity(total);
        for apps in hive_results {
            out.extend(apps);
        }
        out.extend(store);
        out
    }

    /// Resolves a `@`-prefixed indirect resource string (such as a Store app
    /// `DisplayName`) via `SHLoadIndirectString` using a fixed bounded buffer.
    fn load_indirect_string(src: &str) -> Option<String> {
        use windows_sys::Win32::UI::Shell::SHLoadIndirectString;
        if src.is_empty() || src.len() > 4096 || src.contains('\0') {
            return None;
        }
        let src_w = wide(src);
        let mut buf = [0u16; 512];
        let hr = unsafe {
            SHLoadIndirectString(
                src_w.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                std::ptr::null(),
            )
        };
        if hr < 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let resolved = String::from_utf16_lossy(&buf[..len]);
        let trimmed = resolved.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    /// Microsoft Store / MSIX packages registered for this user. They are not
    /// in the Uninstall keys, so without this their folders look abandoned.
    /// Frameworks, resource packages, and inbox/non-removable system packages
    /// are retained with `removable: false` so leftover detection still knows
    /// about them while Installed apps hides them.
    fn store_apps_cancellable(cancel: &AtomicBool) -> Vec<InstalledApp> {
        use winreg::enums::*;
        use winreg::RegKey;
        if cancel.load(Ordering::Relaxed) {
            return vec![];
        }
        const PACKAGES: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
        let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(PACKAGES, KEY_READ)
        else {
            return vec![];
        };
        let windir = windows_dir()
            .ok()
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("WINDIR").map(PathBuf::from));
        let records = key
            .enum_keys()
            .flatten()
            .take_while(|_| !cancel.load(Ordering::Relaxed))
            .filter(|full| !full.split('_').next().unwrap_or("").trim().is_empty())
            .map(|full| {
                let k = key.open_subkey_with_flags(&full, KEY_READ).ok();
                let root: String = k
                    .as_ref()
                    .and_then(|k| k.get_value("PackageRootFolder").ok())
                    .unwrap_or_default();
                let flag = |v: &str| {
                    k.as_ref()
                        .and_then(|k| k.get_value::<u32, _>(v).ok())
                        .unwrap_or(0)
                        != 0
                };
                let display_name: String = k
                    .as_ref()
                    .and_then(|k| k.get_value("DisplayName").ok())
                    .unwrap_or_default();
                StorePackageRecord {
                    full_name: full,
                    display_name,
                    location: clean_path(&root),
                    is_framework: flag("IsFramework"),
                    is_resource_package: flag("IsResourcePackage"),
                    non_removable: flag("NonRemovable"),
                }
            });
        collect_store_apps_cancellable(records, windir.as_deref(), load_indirect_string, cancel)
    }

    /// Windows background mode lowers CPU, I/O and memory priority of the
    /// calling thread. Low memory priority is put back when leaving it.
    pub fn set_background(on: bool) {
        use windows_sys::Win32::System::Threading::*;
        unsafe {
            let mode = if on {
                THREAD_MODE_BACKGROUND_BEGIN
            } else {
                THREAD_MODE_BACKGROUND_END
            };
            SetThreadPriority(GetCurrentThread(), mode);
        }
        if !on {
            low_memory_priority();
        }
    }

    fn open_entry(e: &AppEntry) -> std::io::Result<winreg::RegKey> {
        use winreg::enums::*;
        let hive = if e.machine {
            HKEY_LOCAL_MACHINE
        } else {
            HKEY_CURRENT_USER
        };
        winreg::RegKey::predef(hive).open_subkey_with_flags(&e.key, KEY_READ)
    }

    /// Windows still lists the app. Only "the key is gone" counts as gone:
    /// any other error (access, say) leaves it listed.
    pub fn still_listed(e: &AppEntry) -> bool {
        !matches!(open_entry(e), Err(err) if err.kind() == std::io::ErrorKind::NotFound)
    }

    /// The command Windows Settings runs to uninstall the app, read now:
    /// `msiexec.exe /x {product code}` for a Windows Installer product, else
    /// its UninstallString. Never the "quiet" one: the uninstaller shows its
    /// own steps and questions.
    pub fn uninstall_command(e: &AppEntry) -> Result<String, NotStarted> {
        let k = match open_entry(e) {
            Ok(k) => k,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(NotStarted::AlreadyRemoved);
            }
            Err(err) => {
                return Err(NotStarted::Failed(crate::errors::classify_io_error(
                    &err,
                    crate::errors::IoContext::ReadUninstallEntry,
                )));
            }
        };
        if k.get_value::<u32, _>("NoRemove").unwrap_or(0) == 1 {
            return Err(NotStarted::Failed(crate::errors::UserError::plain(
                "Windows marks it as one that can't be removed.",
            )));
        }
        let code = e.key.rsplit('\\').next().unwrap_or("");
        if k.get_value::<u32, _>("WindowsInstaller").unwrap_or(0) == 1 && is_product_code(code) {
            let msiexec = resolve_system_binary(SystemRoot::System32, "msiexec.exe")
                .map_err(|e| NotStarted::Failed(crate::errors::UserError::plain(e)))?;
            return Ok(format!("\"{}\" /x {code}", msiexec.display()));
        }
        let s: String = k.get_value("UninstallString").unwrap_or_default();
        let s = expand_vars(s.trim());
        if s.is_empty() {
            return Err(NotStarted::Failed(crate::errors::UserError::plain(
                "Windows has no uninstaller for it.",
            )));
        }
        Ok(s)
    }

    /// Handle to a started uninstaller process, closed on drop.
    #[derive(Debug)]
    pub struct UninstallProcess(UninstallProcInner);

    #[derive(Debug)]
    enum UninstallProcInner {
        Handle(windows_sys::Win32::Foundation::HANDLE),
        #[cfg(test)]
        Mock(std::sync::Arc<std::sync::atomic::AtomicBool>),
    }

    // Process handles are safe to move between threads (started on a worker
    // thread, polled and dropped on the UI thread).
    unsafe impl Send for UninstallProcess {}

    impl UninstallProcess {
        /// Non-blocking check: whether the uninstaller process has exited.
        pub fn has_exited(&self) -> bool {
            match &self.0 {
                UninstallProcInner::Handle(h) => {
                    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
                    use windows_sys::Win32::System::Threading::WaitForSingleObject;
                    unsafe { WaitForSingleObject(*h, 0) == WAIT_OBJECT_0 }
                }
                #[cfg(test)]
                UninstallProcInner::Mock(exited) => {
                    exited.load(std::sync::atomic::Ordering::SeqCst)
                }
            }
        }

        #[cfg(test)]
        pub fn mock(exited: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
            Self(UninstallProcInner::Mock(exited))
        }
    }

    impl Drop for UninstallProcess {
        fn drop(&mut self) {
            match self.0 {
                UninstallProcInner::Handle(h) => {
                    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
                    if !h.is_null() && h != INVALID_HANDLE_VALUE {
                        unsafe { CloseHandle(h) };
                    }
                }
                #[cfg(test)]
                UninstallProcInner::Mock(_) => {}
            }
        }
    }

    /// Starts an uninstall command the way Windows does, over Mopper's
    /// window; Windows asks for permission first when the uninstaller needs
    /// it. Returns once it has started (or the prompt was answered), with a
    /// handle to the started process when Windows provides one.
    pub fn start_uninstaller(cmd: &str) -> Result<Option<UninstallProcess>, NotStarted> {
        use windows_sys::Win32::Foundation::{GetLastError, ERROR_CANCELLED, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::UI::Shell::*;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let (raw_file, params) = split_command(cmd);
        if raw_file.is_empty() {
            return Err(NotStarted::Failed(
                crate::errors::UserError::with_next_step(
                    "The uninstall command is empty or ambiguous.",
                    "Use Windows Settings to uninstall this app.",
                ),
            ));
        }
        let file = resolve_uninstaller_exe_with(
            &raw_file,
            system_dir().ok().as_deref(),
            windows_dir().ok().as_deref(),
            |p| Path::new(p).is_file(),
        )
        .map_err(NotStarted::Failed)?;
        let (file_w, params_w) = (wide(&file), wide(&params));
        // ShellExecuteExW may hand the work to shell extensions, which need
        // COM on this thread.
        let _com = ComSta::try_init().ok();
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        // NOASYNC: this thread ends soon after. FLAG_NO_UI: Mopper says what
        // went wrong itself. NOCLOSEPROCESS: keep the process handle so Mopper
        // can tell if the uninstaller closes while Windows still lists the app.
        info.fMask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOCLOSEPROCESS;
        info.hwnd = own_window();
        info.lpFile = file_w.as_ptr();
        if !params.is_empty() {
            info.lpParameters = params_w.as_ptr();
        }
        info.nShow = SW_SHOWNORMAL;
        unsafe {
            if ShellExecuteExW(&mut info) != 0 {
                let proc = if !info.hProcess.is_null() && info.hProcess != INVALID_HANDLE_VALUE {
                    Some(UninstallProcess(UninstallProcInner::Handle(info.hProcess)))
                } else {
                    None
                };
                Ok(proc)
            } else if GetLastError() == ERROR_CANCELLED {
                Err(NotStarted::Declined)
            } else {
                let e = std::io::Error::last_os_error();
                let mut err = crate::errors::classify_io_error(
                    &e,
                    crate::errors::IoContext::StartUninstaller,
                );
                if matches!(e.raw_os_error(), Some(2 | 3))
                    || e.kind() == std::io::ErrorKind::NotFound
                {
                    err = err.with_technical(format!("{file} ({e})"));
                }
                Err(NotStarted::Failed(err))
            }
        }
    }

    /// The calendar date of a Unix time in this PC's time zone, with the
    /// daylight-saving rule that applied on that date.
    pub fn local_date(unix: u64) -> Option<(i32, u32, u32)> {
        use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
        use windows_sys::Win32::System::Time::{
            FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime,
        };
        let t = unix.checked_add(11_644_473_600)?.checked_mul(10_000_000)?;
        let ft = FILETIME {
            dwLowDateTime: t as u32,
            dwHighDateTime: (t >> 32) as u32,
        };
        let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
        let mut local: SYSTEMTIME = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            FileTimeToSystemTime(&ft, &mut utc) != 0
                && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
        };
        ok.then_some((local.wYear as i32, local.wMonth as u32, local.wDay as u32))
    }

    /// Mopper is running as administrator (elevated), so folders refused
    /// now would be refused to *Retry as administrator* too.
    pub fn is_elevated() -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::Security::{
            GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
        };
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
            }
            let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
            let mut len = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                &mut e as *mut _ as *mut _,
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            );
            CloseHandle(token);
            ok != 0 && e.TokenIsElevated != 0
        }
    }

    /// Pages this thread reads are the first to be dropped when memory is
    /// short, so the scan doesn't push other apps out of RAM.
    pub fn low_memory_priority() {
        use windows_sys::Win32::System::Threading::*;
        unsafe {
            let info = MEMORY_PRIORITY_INFORMATION {
                MemoryPriority: MEMORY_PRIORITY_LOW,
            };
            SetThreadInformation(
                GetCurrentThread(),
                ThreadMemoryPriority,
                &info as *const _ as *const _,
                std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
            );
        }
    }

    /// Milliseconds since the last keyboard or mouse input in this session.
    pub fn input_idle_ms() -> Option<u64> {
        use windows_sys::Win32::System::SystemInformation::GetTickCount;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        unsafe {
            let mut li = LASTINPUTINFO {
                cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
                dwTime: 0,
            };
            if GetLastInputInfo(&mut li) == 0 {
                return None;
            }
            Some(GetTickCount().wrapping_sub(li.dwTime) as u64)
        }
    }

    /// Bytes per second written by programs other than Mopper and Windows'
    /// own kernel processes (PDH `\Process(*)\IO Write Bytes/sec`). This
    /// counts what programs ask to write, so writes Windows makes by itself
    /// while Mopper reads folders are not counted. It also counts network
    /// uploads, which only makes the scan back off a little more often.
    pub struct OtherWrites {
        query: windows_sys::Win32::System::Performance::PDH_HQUERY,
        counter: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
        buf: Vec<u8>,
    }

    // The PDH handles are only used from the pace thread that created them.
    unsafe impl Send for OtherWrites {}

    const SKIP: &[&str] = &[
        "_total",
        "idle",
        "system",
        "secure system",
        "registry",
        "memory compression",
    ];

    impl OtherWrites {
        pub fn open() -> Option<Self> {
            use windows_sys::Win32::System::Performance::*;
            let path: Vec<u16> = "\\Process(*)\\IO Write Bytes/sec\0"
                .encode_utf16()
                .collect();
            unsafe {
                let mut query: PDH_HQUERY = std::ptr::null_mut();
                if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                    return None;
                }
                let mut counter: PDH_HCOUNTER = std::ptr::null_mut();
                if PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) != 0 {
                    PdhCloseQuery(query);
                    return None;
                }
                PdhCollectQueryData(query);
                Some(OtherWrites {
                    query,
                    counter,
                    buf: Vec::new(),
                })
            }
        }

        pub fn bytes_per_sec(&mut self) -> Option<f64> {
            use windows_sys::Win32::System::Performance::*;
            const PDH_MORE_DATA: u32 = 0x8000_07D2;
            unsafe {
                if PdhCollectQueryData(self.query) != 0 {
                    return None;
                }
                let (mut size, mut count) = (0u32, 0u32);
                let r = PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut size,
                    &mut count,
                    std::ptr::null_mut(),
                );
                if r != PDH_MORE_DATA || size == 0 {
                    return None;
                }
                // u64-aligned buffer, reused between calls.
                self.buf.resize(size as usize + 8, 0);
                let items = self.buf.as_mut_ptr().add(self.buf.as_ptr().align_offset(8))
                    as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
                if PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut size,
                    &mut count,
                    items,
                ) != 0
                {
                    return None;
                }
                let mut total = 0.0;
                for i in 0..count as usize {
                    let it = &*items.add(i);
                    let mut n = 0;
                    while *it.szName.add(n) != 0 {
                        n += 1;
                    }
                    let name = String::from_utf16_lossy(std::slice::from_raw_parts(it.szName, n))
                        .to_lowercase();
                    if SKIP.contains(&name.as_str()) || name.starts_with("mopper") {
                        continue;
                    }
                    // PDH_CSTATUS_VALID_DATA (0) or PDH_CSTATUS_NEW_DATA (1).
                    if it.FmtValue.CStatus <= 1 {
                        total += it.FmtValue.Anonymous.doubleValue;
                    }
                }
                Some(total)
            }
        }
    }

    pub fn memory_used() -> u64 {
        use windows_sys::Win32::System::ProcessStatus::*;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        unsafe {
            let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            if GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) != 0 {
                c.WorkingSetSize as u64
            } else {
                0
            }
        }
    }

    /// Every running program, with where it was started from when Windows
    /// allows the question (other users' and protected processes don't say).
    pub fn running_processes() -> std::io::Result<Vec<Proc>> {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
        use windows_sys::Win32::System::Threading::*;
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut out = Vec::new();
            let mut buf = vec![0u16; 32_768];
            let mut more = Process32FirstW(snap, &mut e) != 0;
            while more {
                let n = e
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(e.szExeFile.len());
                let name = String::from_utf16_lossy(&e.szExeFile[..n]);
                let mut path = None;
                if e.th32ProcessID != 0 {
                    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, e.th32ProcessID);
                    if !h.is_null() {
                        let mut len = buf.len() as u32;
                        if QueryFullProcessImageNameW(
                            h,
                            PROCESS_NAME_WIN32,
                            buf.as_mut_ptr(),
                            &mut len,
                        ) != 0
                        {
                            path = Some(PathBuf::from(std::ffi::OsString::from_wide(
                                &buf[..len as usize],
                            )));
                        }
                        CloseHandle(h);
                    }
                }
                out.push(Proc { name, path });
                more = Process32NextW(snap, &mut e) != 0;
            }
            CloseHandle(snap);
            Ok(out)
        }
    }

    /// Moves items to the Recycle Bin through the shell, the way File
    /// Explorer does, with no dialogs. Holds the shell's COM apartment open on
    /// this thread for as long as it lives, so it is created once per
    /// cleaning and isn't sent to another thread.
    pub struct Recycler {
        _com: ComSta,
    }

    impl Recycler {
        pub fn new() -> std::io::Result<Recycler> {
            // The shell's file operations need a single-threaded apartment.
            let _com = ComSta::try_init().map_err(hresult_error)?;
            Ok(Recycler { _com })
        }

        /// Before Windows removes the item it says whether it can recycle it
        /// (`TSF_DELETE_RECYCLE_IF_POSSIBLE`); when it can't — too big for
        /// the Bin, or the Bin is turned off for the drive — the callback
        /// stops the operation, so the item stays where it is instead of
        /// being deleted for good. The callback also runs `check` on each
        /// item's resolved filesystem path right before deletion, aborting
        /// with `E_ABORT` if the item was swapped or modified. One item per
        /// operation, so stopping one never stops another.
        pub fn recycle(
            &self,
            path: &Path,
            check: impl Fn(&Path) -> RecycleCheck + Send + Sync + 'static,
        ) -> Recycled {
            use std::os::windows::ffi::OsStringExt;
            use std::sync::{Arc, Mutex};
            use windows::core::{implement, Ref, HRESULT, HSTRING, PCWSTR};
            use windows::Win32::Foundation::E_ABORT;
            use windows::Win32::System::Com::*;
            use windows::Win32::UI::Shell::*;

            #[derive(Default)]
            struct State {
                /// Windows said it can't recycle the item; Mopper stopped it.
                no_bin: bool,
                /// `check` rejected the item inside `PreDeleteItem`; Mopper stopped it.
                rejected: Option<RecycleCheck>,
                /// What Windows reported after trying: result, and whether
                /// the item now exists in the Recycle Bin.
                after: Option<(HRESULT, bool)>,
            }

            #[implement(IFileOperationProgressSink)]
            struct Sink {
                state: Arc<Mutex<State>>,
                check: Box<dyn Fn(&Path) -> RecycleCheck + Send + Sync>,
            }

            #[allow(non_snake_case)]
            impl IFileOperationProgressSink_Impl for Sink_Impl {
                fn PreDeleteItem(
                    &self,
                    flags: u32,
                    item: Ref<IShellItem>,
                ) -> windows::core::Result<()> {
                    if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
                        self.state.lock().unwrap_or_else(|p| p.into_inner()).no_bin = true;
                        return Err(E_ABORT.into());
                    }
                    let Some(shell_item) = item.as_ref() else {
                        self.state
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .rejected = Some(RecycleCheck::Failed(std::io::Error::other(
                            "Windows didn't identify the item to recycle",
                        )));
                        return Err(E_ABORT.into());
                    };
                    let item_path = unsafe {
                        let pwstr = match shell_item.GetDisplayName(SIGDN_FILESYSPATH) {
                            Ok(p) => p,
                            Err(e) => {
                                self.state
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .rejected = Some(RecycleCheck::Failed(hresult_error(e.code())));
                                return Err(E_ABORT.into());
                            }
                        };
                        let os = std::ffi::OsString::from_wide(pwstr.as_wide());
                        CoTaskMemFree(Some(pwstr.0 as *const _));
                        PathBuf::from(os)
                    };
                    match (self.check)(&item_path) {
                        RecycleCheck::Allow => Ok(()),
                        reject => {
                            self.state
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .rejected = Some(reject);
                            Err(E_ABORT.into())
                        }
                    }
                }
                fn PostDeleteItem(
                    &self,
                    _: u32,
                    _: Ref<IShellItem>,
                    hr: HRESULT,
                    in_bin: Ref<IShellItem>,
                ) -> windows::core::Result<()> {
                    self.state.lock().unwrap_or_else(|p| p.into_inner()).after =
                        Some((hr, !in_bin.is_null()));
                    Ok(())
                }
                fn StartOperations(&self) -> windows::core::Result<()> {
                    Ok(())
                }
                fn FinishOperations(&self, _: HRESULT) -> windows::core::Result<()> {
                    Ok(())
                }
                fn PreRenameItem(
                    &self,
                    _: u32,
                    _: Ref<IShellItem>,
                    _: &PCWSTR,
                ) -> windows::core::Result<()> {
                    Ok(())
                }
                fn PostRenameItem(
                    &self,
                    _: u32,
                    _: Ref<IShellItem>,
                    _: &PCWSTR,
                    _: HRESULT,
                    _: Ref<IShellItem>,
                ) -> windows::core::Result<()> {
                    Ok(())
                }
                fn PreMoveItem(
                    &self,
                    _: u32,
                    _: Ref<IShellItem>,
                    _: Ref<IShellItem>,
                    _: &PCWSTR,
                ) -> windows::core::Result<()> {
                    Ok(())
                }
                fn PostMoveItem(
                    &self,
                    _: u32,
                    _: Ref<IShellItem>,
                    _: Ref<IShellItem>,
                    _: &PCWSTR,
                    _: HRESULT,
                    _: Ref<IShellItem>,
                ) -> windows::core::Result<()> {
                    Ok(())
                }
                fn PreCopyItem(
                    &self,
                    _: u32,
                    _: Ref<IShellItem>,
                    _: Ref<IShellItem>,
                    _: &PCWSTR,
                ) -> windows::core::Result<()> {
                    Ok(())
                }
                fn PostCopyItem(
                    &self,
                    _: u32,
                    _: Ref<IShellItem>,
                    _: Ref<IShellItem>,
                    _: &PCWSTR,
                    _: HRESULT,
                    _: Ref<IShellItem>,
                ) -> windows::core::Result<()> {
                    Ok(())
                }
                fn PreNewItem(
                    &self,
                    _: u32,
                    _: Ref<IShellItem>,
                    _: &PCWSTR,
                ) -> windows::core::Result<()> {
                    Ok(())
                }
                fn PostNewItem(
                    &self,
                    _: u32,
                    _: Ref<IShellItem>,
                    _: &PCWSTR,
                    _: &PCWSTR,
                    _: u32,
                    _: HRESULT,
                    _: Ref<IShellItem>,
                ) -> windows::core::Result<()> {
                    Ok(())
                }
                fn UpdateProgress(&self, _: u32, _: u32) -> windows::core::Result<()> {
                    Ok(())
                }
                fn ResetTimer(&self) -> windows::core::Result<()> {
                    Ok(())
                }
                fn PauseTimer(&self) -> windows::core::Result<()> {
                    Ok(())
                }
                fn ResumeTimer(&self) -> windows::core::Result<()> {
                    Ok(())
                }
            }

            let state = Arc::new(Mutex::new(State::default()));
            let result: windows::core::Result<bool> = (|| unsafe {
                let op: IFileOperation =
                    CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
                // No dialogs of any kind; recycle rather than delete. The
                // callback, not a dialog, decides what happens to an item
                // Windows can't recycle.
                op.SetOperationFlags(
                    FOF_NO_UI | FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_ADDUNDORECORD,
                )?;
                let item: IShellItem =
                    SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
                let sink: IFileOperationProgressSink = Sink {
                    state: state.clone(),
                    check: Box::new(check),
                }
                .into();
                op.DeleteItem(&item, &sink)?;
                let performed = op.PerformOperations();
                let aborted = op
                    .GetAnyOperationsAborted()
                    .map(|b| b.as_bool())
                    .unwrap_or(false);
                performed
                    .map(|_| aborted)
                    .or_else(|e| if aborted { Ok(true) } else { Err(e) })
            })();
            let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
            if st.no_bin {
                return Recycled::NoBin;
            }
            if let Some(reject) = st.rejected.take() {
                return match reject {
                    RecycleCheck::Allow => {
                        Recycled::Failed(std::io::Error::other("unexpected recycle check state"))
                    }
                    RecycleCheck::Changed(n) => Recycled::Changed(n),
                    RecycleCheck::Linked => Recycled::Linked,
                    RecycleCheck::Cloud => Recycled::Cloud,
                    RecycleCheck::Failed(e) => Recycled::Failed(e),
                };
            }
            // The shell's own codes for "can't recycle this".
            let no_bin = |hr: HRESULT| {
                [
                    COPYENGINE_E_RECYCLE_SIZE_TOO_BIG,
                    COPYENGINE_E_RECYCLE_FORCE_NUKE,
                    COPYENGINE_E_RECYCLE_BIN_NOT_FOUND,
                ]
                .contains(&hr)
            };
            match (result, st.after) {
                (Err(e), _) if no_bin(e.code()) => Recycled::NoBin,
                (Err(e), _) => Recycled::Failed(hresult_error(e.code())),
                (Ok(_), Some((hr, _))) if no_bin(hr) => Recycled::NoBin,
                (Ok(_), Some((hr, _))) if hr.is_err() => Recycled::Failed(hresult_error(hr)),
                (Ok(_), Some((_, true))) => Recycled::Done,
                (Ok(_), Some((_, false))) => Recycled::DeletedForGood,
                (Ok(true), None) => Recycled::Failed(std::io::Error::other(
                    "Windows stopped the operation before it started",
                )),
                (Ok(false), None) => Recycled::Failed(std::io::Error::other(
                    "Windows didn't report what happened to it",
                )),
            }
        }
    }

    /// A Windows error code as an `io::Error`; Win32 codes keep their number
    /// (so "in use" and "access denied" are recognised), and so do the
    /// shell's copy-engine codes for the same things. Unclassified COM codes
    /// carry their hex only in the error payload so `errors::classify_io_error`
    /// keeps it inside collapsed technical details rather than default UI copy.
    fn hresult_error(hr: windows::core::HRESULT) -> std::io::Error {
        crate::errors::io_error_from_hresult(hr.0 as u32, &hr.message())
    }

    pub fn show_in_explorer(target: &ExplorerTarget) -> Result<(), Box<LaunchError>> {
        use std::os::windows::process::CommandExt;
        let path = target.path();
        let fallback = target.fallback_folder();
        let explorer = resolve_system_binary(SystemRoot::Windows, "explorer.exe").map_err(|e| {
            let err = crate::errors::classify_message(
                e,
                crate::errors::IoContext::LaunchTool {
                    tool: "File Explorer".into(),
                },
            );
            Box::new(LaunchError::explorer(err, fallback.clone()))
        })?;
        std::process::Command::new(explorer)
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn()
            .map(|_| ())
            .map_err(|e| {
                let err = crate::errors::classify_io_error(
                    &e,
                    crate::errors::IoContext::LaunchTool {
                        tool: "File Explorer".into(),
                    },
                );
                Box::new(LaunchError::explorer(err, fallback))
            })
    }

    /// True when Windows client-area animations are disabled in Accessibility
    /// settings (`SPI_GETCLIENTAREAANIMATION` returns FALSE).
    pub fn reduced_motion() -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION,
        };
        let mut enabled: i32 = 1;
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                (&mut enabled as *mut i32).cast(),
                0,
            )
        };
        ok != 0 && enabled == 0
    }

    /// Inspect a single path's kind without following junctions or symlinks.
    /// Cloud reparse points (OneDrive) are not treated as links, matching `walk.rs`.
    pub fn inspect_path_kind(path: &Path) -> PathKind {
        let norm = normalize_inspect_path(path);
        let raw_s = norm.to_string_lossy();
        let is_drive_root =
            raw_s.len() == 3 && raw_s.as_bytes()[1] == b':' && raw_s.as_bytes()[2] == b'\\';
        unsafe {
            if is_drive_root {
                let w = wide(&*raw_s);
                let attr = GetFileAttributesW(w.as_ptr());
                if attr == INVALID_FILE_ATTRIBUTES {
                    let err = GetLastError();
                    return if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
                        PathKind::NotFound
                    } else {
                        let io_err = std::io::Error::from_raw_os_error(err as i32);
                        PathKind::Unreadable(crate::errors::classify_io_error(
                            &io_err,
                            crate::errors::IoContext::InspectFolder,
                        ))
                    };
                }
                return if attr & FILE_ATTRIBUTE_DIRECTORY != 0 {
                    PathKind::Dir
                } else {
                    PathKind::Unreadable(crate::errors::UserError::with_next_step(
                        "Mopper couldn't open that path because it isn't a folder.",
                        "Choose a folder and try again.",
                    ))
                };
            }
            let trimmed = raw_s.trim_end_matches(['\\', '/']);
            let query = if trimmed.starts_with("\\\\") {
                trimmed.to_string()
            } else {
                format!("\\\\?\\{trimmed}")
            };
            let w = wide(&query);
            let mut data: WIN32_FIND_DATAW = std::mem::zeroed();
            let h = FindFirstFileW(w.as_ptr(), &mut data);
            if h == INVALID_HANDLE_VALUE {
                let err = GetLastError();
                return if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
                    PathKind::NotFound
                } else {
                    let io_err = std::io::Error::from_raw_os_error(err as i32);
                    PathKind::Unreadable(crate::errors::classify_io_error(
                        &io_err,
                        crate::errors::IoContext::InspectFolder,
                    ))
                };
            }
            FindClose(h);
            let attr = data.dwFileAttributes;
            let reparse = attr & FILE_ATTRIBUTE_REPARSE_POINT != 0;
            // Name-surrogate tags are junctions/symlinks; cloud tags are not.
            let is_link = reparse && (data.dwReserved0 & 0x2000_0000) != 0;
            if is_link {
                PathKind::Link
            } else if attr & FILE_ATTRIBUTE_DIRECTORY != 0 {
                PathKind::Dir
            } else {
                PathKind::File(((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64)
            }
        }
    }

    /// Native Windows folder picker (`IFileOpenDialog` with `FOS_PICKFOLDERS`).
    /// Run on a background thread so the UI never blocks.
    pub fn pick_folder() -> Option<PathBuf> {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use windows::core::HSTRING;
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
        };
        use windows::Win32::UI::Shell::{
            FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST,
            FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
        };

        struct ComGuard;
        impl Drop for ComGuard {
            fn drop(&mut self) {
                unsafe { CoUninitialize() };
            }
        }

        unsafe {
            if CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_err() {
                return None;
            }
            let _guard = ComGuard;
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let opts = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
                .ok()?;
            let _ = dialog.SetTitle(&HSTRING::from("Choose a folder to inspect"));
            dialog.Show(None).ok()?;
            let item = dialog.GetResult().ok()?;
            let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = PathBuf::from(OsString::from_wide(raw.as_wide()));
            CoTaskMemFree(Some(raw.0 as *const _));
            Some(path)
        }
    }
}

#[cfg(all(windows, test))]
pub use win::installed_apps;
#[cfg(windows)]
pub use win::{
    attach_parent_console, drive_volume_info, drives, free_space, harden_process_search_paths,
    input_idle_ms, inspect_path_kind, installed_apps_cancellable, is_elevated, local_date,
    low_memory_priority, memory_used, pick_folder, recycle_bin, reduced_motion, running_processes,
    set_background, show_in_explorer, start_uninstaller, still_listed, uninstall_command,
    OtherWrites, Recycler, UninstallProcess,
};
#[cfg(windows)]
pub(crate) use win::{own_window, wide, ComSta};

// ------------------------------------------------------------ elsewhere --

#[cfg(not(windows))]
pub fn drives() -> Vec<Drive> {
    let root = std::env::var_os("MOPPER_SCAN_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/".into());
    let (mut total, mut free) = (0, 0);
    if let Ok(c) = std::ffi::CString::new(root.to_string_lossy().as_bytes()) {
        unsafe {
            let mut s: libc::statvfs = std::mem::zeroed();
            if libc::statvfs(c.as_ptr(), &mut s) == 0 {
                total = s.f_blocks as u64 * s.f_frsize as u64;
                free = s.f_bavail as u64 * s.f_frsize as u64;
            }
        }
    }
    if let Some(t) = std::env::var("MOPPER_DEMO_TOTAL")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        total = t;
        free = std::env::var("MOPPER_DEMO_FREE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(free);
    }
    vec![Drive {
        root,
        label: "Local Disk".into(),
        kind: DriveKind::Internal,
        total,
        free,
        recycle_bin: 0,
        bus: None,
        hotplug: None,
    }]
}

#[cfg(not(windows))]
pub fn recycle_bin(_root: &Path) -> u64 {
    0
}

#[cfg(not(windows))]
pub fn reduced_motion() -> bool {
    std::env::var("MOPPER_REDUCED_MOTION")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

#[cfg(not(windows))]
pub fn drive_volume_info(root: &Path) -> Option<(String, u64, u64)> {
    let c = std::ffi::CString::new(root.to_string_lossy().as_bytes()).ok()?;
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut s) == 0).then(|| {
            (
                String::new(),
                s.f_blocks as u64 * s.f_frsize as u64,
                s.f_bavail as u64 * s.f_frsize as u64,
            )
        })
    }
}

#[cfg(not(windows))]
pub fn free_space(root: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(root.to_string_lossy().as_bytes()).ok()?;
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut s) == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
    }
}

/// Dev/test stand-in: `MOPPER_FAKE_APPS="Name|Publisher|Location|Marker;…"`.
/// An app with a marker file that exists can be "uninstalled": it stays
/// listed while the file is there (see `start_uninstaller`).
#[cfg(not(windows))]
pub fn installed_apps_cancellable(cancel: &AtomicBool) -> Vec<InstalledApp> {
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    std::env::var("MOPPER_FAKE_APPS")
        .unwrap_or_default()
        .split(';')
        .filter(|s| !s.is_empty())
        .filter_map(|s| {
            let mut it = s.split('|');
            let name: String = it.next().unwrap_or("").into();
            let publisher = it.next().unwrap_or("").into();
            let location = it.next().filter(|l| !l.is_empty()).map(PathBuf::from);
            let entry = it.next().filter(|m| !m.is_empty()).map(|m| AppEntry {
                machine: false,
                key: m.into(),
            });
            // Like Windows: an uninstalled app isn't listed.
            if entry.as_ref().is_some_and(|e| !still_listed(e)) {
                return None;
            }
            let removable = entry.is_some();
            Some(InstalledApp {
                name,
                publisher,
                location,
                source: AppSource::Programs,
                entry,
                removable,
            })
        })
        .collect()
}

/// Dev stand-in: listed while its marker file exists.
#[cfg(not(windows))]
pub fn still_listed(e: &AppEntry) -> bool {
    Path::new(&e.key).exists()
}

/// Dev stand-in: there is no uninstaller to read on Linux.
#[cfg(not(windows))]
pub fn uninstall_command(e: &AppEntry) -> Result<String, NotStarted> {
    if still_listed(e) {
        Ok(format!("(dev stand-in: delete {} to finish)", e.key))
    } else {
        Err(NotStarted::AlreadyRemoved)
    }
}

/// Stand-in for a Windows uninstaller process handle (development and tests on Linux).
#[cfg(not(windows))]
#[derive(Debug)]
pub struct UninstallProcess {
    #[cfg(test)]
    exited: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(not(windows))]
impl UninstallProcess {
    /// Non-blocking check: whether the uninstaller process has exited.
    pub fn has_exited(&self) -> bool {
        #[cfg(test)]
        {
            self.exited.load(std::sync::atomic::Ordering::SeqCst)
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    #[cfg(test)]
    pub fn mock(exited: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        Self { exited }
    }
}

/// Dev stand-in: starts nothing. Deleting the marker file plays the part
/// of the uninstaller finishing.
#[cfg(not(windows))]
pub fn start_uninstaller(_cmd: &str) -> Result<Option<UninstallProcess>, NotStarted> {
    Ok(None)
}

/// Running programs from /proc (development and tests on Linux).
#[cfg(not(windows))]
pub fn running_processes() -> std::io::Result<Vec<Proc>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir("/proc")?.flatten() {
        let pid = e.file_name();
        if !pid.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let path = std::fs::read_link(e.path().join("exe")).ok();
        let name = match path.as_ref().and_then(|p| p.file_name()) {
            Some(n) => n.to_string_lossy().into_owned(),
            None => std::fs::read_to_string(e.path().join("comm"))
                .map(|s| s.trim().to_string())
                .unwrap_or_default(),
        };
        out.push(Proc { name, path });
    }
    Ok(out)
}

/// Tests only: the Linux stand-in for the Recycle Bin is a folder with this
/// name in the nearest folder above the item that has one (each test makes
/// its own), and an item whose name contains [`TEST_NO_BIN`] is one Windows
/// would refuse to recycle.
#[cfg(all(test, not(windows)))]
pub(crate) const TEST_BIN: &str = "zz-test-bin";
#[cfg(all(test, not(windows)))]
pub(crate) const TEST_NO_BIN: &str = "zzq-too-big-for-the-bin";
/// Tests only: Windows says it can't find an item with this in its name, and
/// leaves it where it is.
#[cfg(all(test, not(windows)))]
pub(crate) const TEST_NOT_FOUND: &str = "zzq-windows-cannot-find-this";

/// Linux has no Recycle Bin Mopper uses. Tests move items into a folder
/// instead, by rename, as Windows does on the same drive.
#[cfg(not(windows))]
pub struct Recycler;

#[cfg(not(windows))]
impl Recycler {
    pub fn new() -> std::io::Result<Recycler> {
        Ok(Recycler)
    }

    pub fn recycle(
        &self,
        path: &Path,
        check: impl Fn(&Path) -> RecycleCheck + Send + Sync + 'static,
    ) -> Recycled {
        #[cfg(test)]
        {
            use std::sync::atomic::{AtomicU64, Ordering};
            static N: AtomicU64 = AtomicU64::new(0);
            if path.to_string_lossy().contains(TEST_NO_BIN) {
                return Recycled::NoBin;
            }
            if path.to_string_lossy().contains(TEST_NOT_FOUND) {
                return Recycled::Failed(std::io::ErrorKind::NotFound.into());
            }
            match check(path) {
                RecycleCheck::Allow => {}
                RecycleCheck::Changed(n) => return Recycled::Changed(n),
                RecycleCheck::Linked => return Recycled::Linked,
                RecycleCheck::Cloud => return Recycled::Cloud,
                RecycleCheck::Failed(e) => return Recycled::Failed(e),
            }
            let bin = path
                .ancestors()
                .skip(1)
                .map(|a| a.join(TEST_BIN))
                .find(|b| b.is_dir());
            if let Some(bin) = bin {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let to = bin.join(format!("{}-{name}", N.fetch_add(1, Ordering::Relaxed)));
                return match std::fs::rename(path, to) {
                    Ok(()) => Recycled::Done,
                    Err(e) => Recycled::Failed(e),
                };
            }
        }
        let _ = (path, check);
        Recycled::Failed(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Mopper only recycles on Windows",
        ))
    }
}

#[cfg(not(windows))]
pub fn set_background(_on: bool) {}
/// Only Windows has *Retry as administrator*; elsewhere this says no.
#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}
/// The calendar date of a Unix time in this machine's time zone.
#[cfg(not(windows))]
pub fn local_date(unix: u64) -> Option<(i32, u32, u32)> {
    let t: libc::time_t = unix.try_into().ok()?;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::localtime_r(&t, &mut tm) };
    (!r.is_null()).then_some((tm.tm_year + 1900, (tm.tm_mon + 1) as u32, tm.tm_mday as u32))
}
#[cfg(not(windows))]
pub fn low_memory_priority() {}
#[cfg(not(windows))]
pub fn input_idle_ms() -> Option<u64> {
    None
}
#[cfg(not(windows))]
pub struct OtherWrites;
#[cfg(not(windows))]
impl OtherWrites {
    pub fn open() -> Option<Self> {
        None
    }
    pub fn bytes_per_sec(&mut self) -> Option<f64> {
        None
    }
}

#[cfg(not(windows))]
pub fn memory_used() -> u64 {
    std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
        .map(|pages| pages * 4096)
        .unwrap_or(0)
}

#[cfg(not(windows))]
pub fn show_in_explorer(target: &ExplorerTarget) -> Result<(), Box<LaunchError>> {
    let path = target.path();
    let open_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(path);
    std::process::Command::new("xdg-open")
        .arg(open_dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| {
            let err = crate::errors::classify_io_error(
                &e,
                crate::errors::IoContext::LaunchTool {
                    tool: "File Explorer".into(),
                },
            );
            Box::new(LaunchError::explorer(err, target.fallback_folder()))
        })
}

#[cfg(not(windows))]
pub fn harden_process_search_paths() {}

#[cfg(not(windows))]
pub fn attach_parent_console() {}

#[cfg(not(windows))]
pub fn inspect_path_kind(path: &Path) -> PathKind {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => PathKind::Link,
        Ok(m) if m.is_dir() => PathKind::Dir,
        Ok(m) if m.is_file() => PathKind::File(m.len()),
        Ok(_) => PathKind::Unreadable(crate::errors::UserError::with_next_step(
            "Mopper couldn't open that item because it isn't a regular file or folder.",
            "Choose a regular folder or file and try again.",
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => PathKind::NotFound,
        Err(e) => PathKind::Unreadable(crate::errors::classify_io_error(
            &e,
            crate::errors::IoContext::InspectFolder,
        )),
    }
}

#[cfg(not(windows))]
pub fn pick_folder() -> Option<PathBuf> {
    std::env::var_os("MOPPER_PICK_FOLDER")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// What a target path is, checked without following symlinks or junctions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathKind {
    Dir,
    File(u64),
    Link,
    NotFound,
    Unreadable(crate::errors::UserError),
}

/// Normalize a user-supplied path (from drag-and-drop or folder picker) without
/// touching the filesystem. Strips `\\?\` prefixes and trailing separators while
/// keeping drive roots (`C:\`), UNC roots (`\\server\share`), and `/` intact.
pub fn normalize_inspect_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    let mut s = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.into_owned()
    };
    let bytes = s.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        s.push('\\');
        return PathBuf::from(s);
    }
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        while s.len() > 3 && s.ends_with(['\\', '/']) {
            s.pop();
        }
        if s.len() == 3 {
            let mut root = s[..2].to_string();
            root.push('\\');
            return PathBuf::from(root);
        }
        return PathBuf::from(s);
    }
    if s.starts_with(r"\\") {
        while s.len() > 2 && s.ends_with(['\\', '/']) {
            s.pop();
        }
        return PathBuf::from(s);
    }
    while s.len() > 1 && s.ends_with(['\\', '/']) {
        s.pop();
    }
    PathBuf::from(s)
}

/// Clickable breadcrumb segments `(label, full_path)` from root down to `path`.
/// Handles Windows drive paths, UNC paths, and Unix paths consistently.
pub fn ancestor_paths(path: &Path) -> Vec<(String, PathBuf)> {
    let norm = normalize_inspect_path(path);
    let s = norm.to_string_lossy();
    let mut out = Vec::new();
    let bytes = s.as_bytes();

    // Windows drive path, e.g. `C:\Users\Alex\AppData`
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = &s[..2];
        let mut cur = format!("{drive}\\");
        out.push((drive.to_string(), PathBuf::from(&cur)));
        let rest = s[2..].trim_start_matches(['\\', '/']);
        for part in rest.split(['\\', '/']).filter(|p| !p.is_empty()) {
            if !cur.ends_with('\\') {
                cur.push('\\');
            }
            cur.push_str(part);
            out.push((part.to_string(), PathBuf::from(&cur)));
        }
        return out;
    }

    // UNC path, e.g. `\\server\share\dir`
    if let Some(rest) = s.strip_prefix(r"\\") {
        let parts: Vec<&str> = rest.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
        if parts.len() >= 2 {
            let mut cur = format!(r"\\{}\{}", parts[0], parts[1]);
            out.push((cur.clone(), PathBuf::from(&cur)));
            for part in &parts[2..] {
                cur.push('\\');
                cur.push_str(part);
                out.push(((*part).to_string(), PathBuf::from(&cur)));
            }
            return out;
        }
    }

    // Unix absolute path, e.g. `/tmp/a/b`
    if let Some(rest) = s.strip_prefix('/') {
        let mut cur = String::from("/");
        out.push(("/".to_string(), PathBuf::from(&cur)));
        for part in rest.split('/').filter(|p| !p.is_empty()) {
            if cur.len() > 1 {
                cur.push('/');
            }
            cur.push_str(part);
            out.push((part.to_string(), PathBuf::from(&cur)));
        }
        return out;
    }

    // Fallback for relative paths
    let mut cur = PathBuf::new();
    for part in comps(&norm) {
        cur.push(&part);
        out.push((part, cur.clone()));
    }
    out
}

/// Target for opening or revealing an item in File Explorer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExplorerTarget {
    /// A folder to reveal in File Explorer (error recovery copies this folder path).
    Folder(PathBuf),
    /// A file or link to reveal in File Explorer (error recovery copies its parent folder).
    File(PathBuf),
}

impl ExplorerTarget {
    pub fn path(&self) -> &Path {
        match self {
            ExplorerTarget::Folder(p) | ExplorerTarget::File(p) => p,
        }
    }

    /// Folder path copied by error recovery ("Copy folder path") without filesystem I/O.
    /// Returns the normalized folder path for `Folder`, and the parent folder for `File`.
    pub fn fallback_folder(&self) -> String {
        match self {
            ExplorerTarget::Folder(path) => normalize_inspect_path(path).display().to_string(),
            ExplorerTarget::File(path) => {
                let crumbs = ancestor_paths(path);
                if crumbs.len() >= 2 {
                    crumbs[crumbs.len() - 2].1.display().to_string()
                } else {
                    normalize_inspect_path(path).display().to_string()
                }
            }
        }
    }
}

/// Windows tools Mopper may open when you click them (decision 18). Opening a
/// tool changes nothing; the person decides what to do inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WinTool {
    /// Settings › System › Storage (temporary files, previous Windows).
    StorageSettings,
    RecycleBin,
    /// System Properties › System Protection (restore points).
    SystemProtection,
    /// Performance Options (virtual memory / page file is under Advanced).
    PerformanceOptions,
    /// Settings › Apps › Installed apps, where Store apps are uninstalled.
    InstalledApps,
}

/// Typed failure returned when File Explorer or a Windows Settings tool
/// cannot be resolved or started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchError {
    /// Plain-English tool name (e.g. `"File Explorer"`, `"Storage settings"`).
    pub tool: String,
    /// Plain-English summary, next step, and optional collapsed technical detail.
    pub error: crate::errors::UserError,
    /// Copyable folder path or Windows Settings shortcut/command for manual recovery.
    pub fallback: String,
    /// Label for the one-click Copy button.
    pub fallback_label: &'static str,
}

impl LaunchError {
    pub fn explorer(mut error: crate::errors::UserError, folder_path: String) -> Self {
        error.next_step = Some(
            "Copy the folder path below and paste it into File Explorer's address bar.".into(),
        );
        Self {
            tool: "File Explorer".into(),
            error,
            fallback: folder_path,
            fallback_label: "Copy folder path",
        }
    }

    #[cfg(any(windows, test))]
    pub fn for_tool(tool: WinTool, mut error: crate::errors::UserError) -> Self {
        error.next_step = Some(tool.manual_hint().into());
        Self {
            tool: tool.tool_name().into(),
            error,
            fallback: tool.fallback_target().into(),
            fallback_label: tool.fallback_label(),
        }
    }
}

impl WinTool {
    pub fn label(self) -> &'static str {
        match self {
            WinTool::StorageSettings => "Open Storage settings",
            WinTool::RecycleBin => "Open Recycle Bin",
            WinTool::SystemProtection => "Open System Protection",
            WinTool::PerformanceOptions => "Open Performance Options",
            WinTool::InstalledApps => "Open Installed apps",
        }
    }

    /// Plain-English name of the tool (without the leading "Open ").
    #[cfg(any(windows, test))]
    pub fn tool_name(self) -> &'static str {
        match self {
            WinTool::StorageSettings => "Storage settings",
            WinTool::RecycleBin => "Recycle Bin",
            WinTool::SystemProtection => "System Protection",
            WinTool::PerformanceOptions => "Performance Options",
            WinTool::InstalledApps => "Installed apps",
        }
    }

    /// Copyable Windows Settings URI or command for opening the tool manually.
    #[cfg(any(windows, test))]
    pub fn fallback_target(self) -> &'static str {
        match self {
            WinTool::StorageSettings => "ms-settings:storagesense",
            WinTool::RecycleBin => "shell:RecycleBinFolder",
            WinTool::SystemProtection => "SystemPropertiesProtection.exe",
            WinTool::PerformanceOptions => "SystemPropertiesPerformance.exe",
            WinTool::InstalledApps => "ms-settings:appsfeatures",
        }
    }

    /// Label for the Copy button when this tool fails to launch.
    #[cfg(any(windows, test))]
    pub fn fallback_label(self) -> &'static str {
        match self {
            WinTool::StorageSettings | WinTool::InstalledApps => "Copy Settings link",
            WinTool::RecycleBin => "Copy Recycle Bin path",
            WinTool::SystemProtection | WinTool::PerformanceOptions => "Copy command",
        }
    }

    /// Plain-English manual recovery guidance when Windows fails to launch this tool.
    #[cfg(any(windows, test))]
    pub fn manual_hint(self) -> &'static str {
        match self {
            WinTool::StorageSettings => {
                "Open Settings › System › Storage manually, or copy the link below to paste into Run (Win+R)."
            }
            WinTool::RecycleBin => {
                "Open the Recycle Bin from your desktop, or copy the path below to paste into Run (Win+R)."
            }
            WinTool::SystemProtection => {
                "Open System › System protection from Windows Search, or copy the command below to paste into Run (Win+R)."
            }
            WinTool::PerformanceOptions => {
                "Search for \"Adjust the appearance and performance of Windows\", or copy the command below to paste into Run (Win+R)."
            }
            WinTool::InstalledApps => {
                "Open Settings › Apps › Installed apps manually, or copy the link below to paste into Run (Win+R)."
            }
        }
    }
}

fn tool_spec(tool: WinTool) -> (SystemRoot, &'static str, Option<&'static str>) {
    match tool {
        WinTool::StorageSettings => (
            SystemRoot::Windows,
            "explorer.exe",
            Some("ms-settings:storagesense"),
        ),
        WinTool::RecycleBin => (
            SystemRoot::Windows,
            "explorer.exe",
            Some("shell:RecycleBinFolder"),
        ),
        WinTool::SystemProtection => (SystemRoot::System32, "SystemPropertiesProtection.exe", None),
        WinTool::PerformanceOptions => (
            SystemRoot::System32,
            "SystemPropertiesPerformance.exe",
            None,
        ),
        WinTool::InstalledApps => (
            SystemRoot::Windows,
            "explorer.exe",
            Some("ms-settings:appsfeatures"),
        ),
    }
}

pub fn open_tool(tool: WinTool) -> Result<(), Box<LaunchError>> {
    let (root, program, arg) = tool_spec(tool);
    #[cfg(windows)]
    {
        let exe = win::resolve_system_binary(root, program).map_err(|e| {
            let err = crate::errors::classify_message(
                e,
                crate::errors::IoContext::LaunchTool {
                    tool: tool.tool_name().into(),
                },
            );
            Box::new(LaunchError::for_tool(tool, err))
        })?;
        let mut c = std::process::Command::new(exe);
        if let Some(a) = arg {
            c.arg(a);
        }
        c.spawn().map(|_| ()).map_err(|e| {
            let err = crate::errors::classify_io_error(
                &e,
                crate::errors::IoContext::LaunchTool {
                    tool: tool.tool_name().into(),
                },
            );
            Box::new(LaunchError::for_tool(tool, err))
        })
    }
    #[cfg(not(windows))]
    {
        let _ = (root, program, arg);
        Ok(())
    }
}

/// Path components as strings, splitting on both `\` and `/` so Windows paths
/// behave the same when tests run on Linux.
pub fn comps(p: &Path) -> Vec<String> {
    p.to_string_lossy()
        .split(['\\', '/'])
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Components of `child` below `parent` (empty if not inside it).
pub fn rel_comps(child: &Path, parent: &Path) -> Vec<String> {
    if !is_within(child, parent) {
        return vec![];
    }
    let c = comps(child);
    let n = comps(parent).len();
    c.get(n..).map(<[String]>::to_vec).unwrap_or_default()
}

// ------------------------------------------ on-demand allocated disk space --

/// Reason why an on-demand *Check space on disk* run could not measure the
/// requested root path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskSpaceRootIssue {
    /// The root path is a symbolic link or junction (never followed).
    Link,
    /// The root path no longer exists or was moved.
    NotFound,
    /// The root path could not be queried or read.
    Unreadable,
}

/// Result of an on-demand *Check space on disk* measurement for one folder.
///
/// Read-only: skips junctions/symlinks and cloud-only placeholders (never
/// hydrates OneDrive files), deduplicates hard links inside the sampled
/// folder, and reports files that also have hard links outside it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiskSpaceSample {
    /// Sum of local logical file sizes (non-cloud, non-link files) measured.
    pub logical_bytes: u64,
    /// Unique allocated bytes on disk (deduplicated across internal hard links).
    pub allocated_bytes: u64,
    /// Number of local regular files measured.
    pub files_measured: u64,
    /// Duplicate hard-link entries inside the sampled folder that were counted
    /// once in `allocated_bytes`.
    pub internal_hard_links: u64,
    /// Allocated bytes avoided from double-counting via internal hard-link deduplication.
    pub internal_hard_link_bytes: u64,
    /// Unique files whose total link count exceeds the links seen inside this
    /// folder (meaning at least one hard link exists outside this folder).
    pub external_hard_link_files: u64,
    /// Allocated bytes belonging to files that also have links outside this folder.
    pub external_hard_link_bytes: u64,
    /// Cloud-only placeholder files skipped (0 B allocated, never hydrated).
    pub cloud_files_skipped: u64,
    /// Files or subfolders that could not be queried.
    pub unreadable: u64,
    /// Set when the root path itself is a link, missing, or unreadable.
    pub root_issue: Option<DiskSpaceRootIssue>,
    /// True if the check was cancelled before finishing.
    pub cancelled: bool,
}

/// Tracks hard-link identities `(volume_id, file_id)` during a bounded folder
/// disk-space sample. Single-link files (`nlink <= 1`) bypass the map so memory
/// scales only with hard-linked files.
#[derive(Default)]
struct HardLinkTracker {
    sample: DiskSpaceSample,
    /// `(volume_id, file_id) -> (total_nlink, seen_in_folder, allocated_bytes)`
    seen_links: std::collections::HashMap<(u64, u64), (u32, u32, u64)>,
}

impl HardLinkTracker {
    fn record_file(&mut self, logical: u64, allocated: u64, link: Option<(u64, u64, u32)>) {
        self.sample.logical_bytes = self.sample.logical_bytes.saturating_add(logical);
        self.sample.files_measured = self.sample.files_measured.saturating_add(1);
        if let Some((vol, id, nlink)) = link.filter(|&(_, _, n)| n > 1) {
            match self.seen_links.entry((vol, id)) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    let (total_nlink, seen, alloc) = e.get_mut();
                    *total_nlink = (*total_nlink).max(nlink);
                    *seen = seen.saturating_add(1);
                    self.sample.internal_hard_links =
                        self.sample.internal_hard_links.saturating_add(1);
                    self.sample.internal_hard_link_bytes =
                        self.sample.internal_hard_link_bytes.saturating_add(*alloc);
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert((nlink, 1, allocated));
                    self.sample.allocated_bytes =
                        self.sample.allocated_bytes.saturating_add(allocated);
                }
            }
        } else {
            self.sample.allocated_bytes = self.sample.allocated_bytes.saturating_add(allocated);
        }
    }

    fn merge(&mut self, mut other: Self) {
        self.sample.logical_bytes = self
            .sample
            .logical_bytes
            .saturating_add(other.sample.logical_bytes);
        self.sample.allocated_bytes = self
            .sample
            .allocated_bytes
            .saturating_add(other.sample.allocated_bytes);
        self.sample.files_measured = self
            .sample
            .files_measured
            .saturating_add(other.sample.files_measured);
        self.sample.internal_hard_links = self
            .sample
            .internal_hard_links
            .saturating_add(other.sample.internal_hard_links);
        self.sample.internal_hard_link_bytes = self
            .sample
            .internal_hard_link_bytes
            .saturating_add(other.sample.internal_hard_link_bytes);
        self.sample.cloud_files_skipped = self
            .sample
            .cloud_files_skipped
            .saturating_add(other.sample.cloud_files_skipped);
        self.sample.unreadable = self
            .sample
            .unreadable
            .saturating_add(other.sample.unreadable);

        if other.seen_links.len() > self.seen_links.len() {
            std::mem::swap(&mut self.seen_links, &mut other.seen_links);
        }
        if other.seen_links.is_empty() {
            return;
        }
        for (key, (other_total, other_seen, other_alloc)) in other.seen_links {
            match self.seen_links.entry(key) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    let (total_nlink, seen, alloc) = e.get_mut();
                    *total_nlink = (*total_nlink).max(other_total);
                    *seen = seen.saturating_add(other_seen);
                    self.sample.allocated_bytes =
                        self.sample.allocated_bytes.saturating_sub(other_alloc);
                    self.sample.internal_hard_links =
                        self.sample.internal_hard_links.saturating_add(1);
                    self.sample.internal_hard_link_bytes =
                        self.sample.internal_hard_link_bytes.saturating_add(*alloc);
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert((other_total, other_seen, other_alloc));
                }
            }
        }
    }

    fn finish(mut self, cancelled: bool) -> DiskSpaceSample {
        for &(total_nlink, seen, allocated) in self.seen_links.values() {
            if total_nlink > seen {
                self.sample.external_hard_link_files =
                    self.sample.external_hard_link_files.saturating_add(1);
                self.sample.external_hard_link_bytes = self
                    .sample
                    .external_hard_link_bytes
                    .saturating_add(allocated);
            }
        }
        self.sample.cancelled = cancelled;
        self.sample
    }
}

pub enum FileAllocation {
    Measured {
        allocated: u64,
        link: Option<(u64, u64, u32)>,
    },
    #[cfg(any(windows, test))]
    CloudOnly,
    SkipLink,
    Unreadable,
}

/// Writes a Windows extended-length directory prefix (`\\?\<dir>\`) into `buf`
/// without a trailing NUL, reusing its capacity so callers can truncate back to
/// the prefix and append each filename + NUL. Paths already starting with `\\`
/// (UNC or `\\?\...`) are not given another prefix, and paths already ending
/// with `\` or `/` do not receive a duplicate separator.
#[cfg(any(windows, test))]
fn write_windows_extended_dir_prefix(wide_units: impl Iterator<Item = u16>, buf: &mut Vec<u16>) {
    buf.clear();
    let mut it = wide_units;
    let first = it.next();
    let second = it.next();
    let has_prefix = first == Some(b'\\' as u16) && second == Some(b'\\' as u16);
    if !has_prefix {
        buf.extend_from_slice(&[b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16]);
    }
    if let Some(c) = first {
        buf.push(c);
    }
    if let Some(c) = second {
        buf.push(c);
    }
    buf.extend(it);
    if !matches!(buf.last().copied(), Some(c) if c == b'\\' as u16 || c == b'/' as u16) {
        buf.push(b'\\' as u16);
    }
}

/// Queries allocated disk space and hard-link identity for a NUL-terminated
/// UTF-16 Windows path (`wide_path`).
///
/// Every file's size on disk comes from `FileCompressionInfo` on the handle
/// that is already open, falling back to `GetCompressedFileSizeW` on error.
/// Never trust the attributes to say a file is stored at its full size:
/// Windows doesn't mark CompactOS (WOF) files as compressed, sparse or a
/// reparse point. Visible non-cloud reparse points use
/// `GetCompressedFileSizeW`.
#[cfg(windows)]
unsafe fn query_file_allocation_wide(wide_path: *const u16) -> FileAllocation {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, INVALID_HANDLE_VALUE, NO_ERROR,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FileAttributeTagInfo, FileCompressionInfo, GetCompressedFileSizeW,
        GetFileInformationByHandle, GetFileInformationByHandleEx, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
        FILE_COMPRESSION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, INVALID_FILE_SIZE, OPEN_EXISTING,
    };

    // Open with FILE_READ_ATTRIBUTES + FILE_FLAG_OPEN_REPARSE_POINT so we
    // never hydrate cloud-only files or follow symlinks/junctions.
    let h = CreateFileW(
        wide_path,
        FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        std::ptr::null(),
        OPEN_EXISTING,
        FILE_FLAG_OPEN_REPARSE_POINT,
        std::ptr::null_mut(),
    );
    if h == INVALID_HANDLE_VALUE {
        return FileAllocation::Unreadable;
    }
    let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
    if GetFileInformationByHandle(h, &mut info) == 0 {
        CloseHandle(h);
        return FileAllocation::Unreadable;
    }
    let attr = info.dwFileAttributes;
    if attr & FILE_ATTRIBUTE_DIRECTORY != 0 {
        CloseHandle(h);
        return FileAllocation::SkipLink;
    }
    if attr
        & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_OFFLINE)
        != 0
    {
        CloseHandle(h);
        return FileAllocation::CloudOnly;
    }

    let allocated = if attr & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        let mut tag_info: FILE_ATTRIBUTE_TAG_INFO = std::mem::zeroed();
        let tag_ok = GetFileInformationByHandleEx(
            h,
            FileAttributeTagInfo,
            (&mut tag_info as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
            std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        ) != 0;
        CloseHandle(h);
        if !tag_ok || (tag_info.ReparseTag & 0x2000_0000) != 0 {
            return FileAllocation::SkipLink;
        }
        let mut high = 0u32;
        let low = GetCompressedFileSizeW(wide_path, &mut high);
        if low == INVALID_FILE_SIZE && GetLastError() != NO_ERROR {
            return FileAllocation::Unreadable;
        }
        ((high as u64) << 32) | low as u64
    } else {
        let mut comp: FILE_COMPRESSION_INFO = std::mem::zeroed();
        let comp_ok = GetFileInformationByHandleEx(
            h,
            FileCompressionInfo,
            (&mut comp as *mut FILE_COMPRESSION_INFO).cast(),
            std::mem::size_of::<FILE_COMPRESSION_INFO>() as u32,
        ) != 0;
        CloseHandle(h);
        if comp_ok && comp.CompressedFileSize >= 0 {
            comp.CompressedFileSize as u64
        } else {
            let mut high = 0u32;
            let low = GetCompressedFileSizeW(wide_path, &mut high);
            if low == INVALID_FILE_SIZE && GetLastError() != NO_ERROR {
                return FileAllocation::Unreadable;
            }
            ((high as u64) << 32) | low as u64
        }
    };

    let vol = info.dwVolumeSerialNumber as u64;
    let id = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    FileAllocation::Measured {
        allocated,
        link: Some((vol, id, info.nNumberOfLinks)),
    }
}

#[cfg(windows)]
pub fn query_file_allocation(path: &Path) -> FileAllocation {
    use std::os::windows::ffi::OsStrExt;
    let mut wide = Vec::with_capacity(268);
    let mut it = path.as_os_str().encode_wide();
    let first = it.next();
    let second = it.next();
    let has_prefix = first == Some(b'\\' as u16) && second == Some(b'\\' as u16);
    if !has_prefix {
        wide.extend_from_slice(&[b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16]);
    }
    if let Some(c) = first {
        wide.push(c);
    }
    if let Some(c) = second {
        wide.push(c);
    }
    wide.extend(it);
    wide.push(0);
    // SAFETY: `wide` is NUL-terminated immediately above.
    unsafe { query_file_allocation_wide(wide.as_ptr()) }
}

#[cfg(not(windows))]
pub fn query_file_allocation(path: &Path) -> FileAllocation {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return FileAllocation::Unreadable;
    };
    if meta.file_type().is_symlink() || meta.is_dir() {
        return FileAllocation::SkipLink;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let allocated = meta.blocks().saturating_mul(512);
        let nlink = meta.nlink().min(u32::MAX as u64) as u32;
        FileAllocation::Measured {
            allocated,
            link: Some((meta.dev(), meta.ino(), nlink)),
        }
    }
    #[cfg(not(unix))]
    {
        FileAllocation::Measured {
            allocated: meta.len(),
            link: None,
        }
    }
}

#[cfg(windows)]
type WorkerTrackerSlot = (HardLinkTracker, Vec<u16>);
#[cfg(not(windows))]
type WorkerTrackerSlot = HardLinkTracker;

/// Per-worker `HardLinkTracker` pool (plus a reusable UTF-16 path buffer on
/// Windows) shared across a full `walk_disk_space_dir` traversal so tracker
/// creation and merging scale with Rayon worker threads rather than branching
/// directories.
struct WorkerTrackers {
    slots: Vec<std::sync::Mutex<Option<WorkerTrackerSlot>>>,
    fallback: std::sync::Mutex<Option<WorkerTrackerSlot>>,
    #[cfg(test)]
    created: std::sync::atomic::AtomicUsize,
}

impl WorkerTrackers {
    fn new() -> Self {
        let slots = (0..rayon::current_num_threads())
            .map(|_| std::sync::Mutex::new(None))
            .collect();
        Self {
            slots,
            fallback: std::sync::Mutex::new(None),
            #[cfg(test)]
            created: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Runs `f` with the current Rayon worker's tracker slot (lazily
    /// initialized), or `fallback` when called outside a Rayon worker thread.
    /// Callers must not recurse or schedule Rayon work inside `f`.
    fn with_local<R>(&self, f: impl FnOnce(&mut WorkerTrackerSlot) -> R) -> R {
        let slot = rayon::current_thread_index()
            .and_then(|idx| self.slots.get(idx))
            .unwrap_or(&self.fallback);
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.get_or_insert_with(|| {
            #[cfg(test)]
            self.created.fetch_add(1, Ordering::Relaxed);
            #[cfg(windows)]
            {
                (HardLinkTracker::default(), Vec::with_capacity(268))
            }
            #[cfg(not(windows))]
            {
                HardLinkTracker::default()
            }
        });
        f(entry)
    }

    fn into_merged(self) -> HardLinkTracker {
        let mut iter = self
            .slots
            .into_iter()
            .chain(std::iter::once(self.fallback))
            .filter_map(|slot| {
                let entry = slot.into_inner().unwrap_or_else(|e| e.into_inner())?;
                #[cfg(windows)]
                let tracker = entry.0;
                #[cfg(not(windows))]
                let tracker = entry;
                Some(tracker)
            });
        let Some(mut acc) = iter.next() else {
            return HardLinkTracker::default();
        };
        for tracker in iter {
            acc.merge(tracker);
        }
        acc
    }

    #[cfg(test)]
    fn created_count(&self) -> usize {
        self.created.load(Ordering::Relaxed)
    }
}

fn walk_disk_space_dir(
    dir: &Path,
    trackers: &WorkerTrackers,
    cancel: &AtomicBool,
    progress: &std::sync::atomic::AtomicU64,
) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let mut subdirs: Vec<PathBuf> = Vec::new();
    let mut cancelled_in_dir = false;
    let mut entry_count = 0u32;
    let mut dir_progress = 0u64;

    #[cfg(not(windows))]
    let mut file_path = dir.to_path_buf();

    trackers.with_local(|slot| {
        #[cfg(windows)]
        let (tracker, wide_buf) = slot;
        #[cfg(not(windows))]
        let tracker = slot;

        #[cfg(windows)]
        let prefix_len = {
            use std::os::windows::ffi::OsStrExt;
            write_windows_extended_dir_prefix(dir.as_os_str().encode_wide(), wide_buf);
            wide_buf.len()
        };

        let res = crate::walk::list_dir(dir, &mut |e| {
            if cancelled_in_dir {
                return;
            }
            entry_count = entry_count.wrapping_add(1);
            if entry_count & 63 == 0 && cancel.load(Ordering::Relaxed) {
                cancelled_in_dir = true;
                return;
            }
            if e.is_link {
                return;
            }
            if e.is_dir {
                subdirs.push(e.join_to(dir));
                return;
            }
            if e.cloud {
                tracker.sample.cloud_files_skipped =
                    tracker.sample.cloud_files_skipped.saturating_add(1);
                dir_progress += 1;
                if dir_progress >= 256 {
                    progress.fetch_add(dir_progress, Ordering::Relaxed);
                    dir_progress = 0;
                }
                return;
            }

            #[cfg(windows)]
            let alloc = {
                wide_buf.truncate(prefix_len);
                wide_buf.extend_from_slice(e.raw_name_wide());
                wide_buf.push(0);
                // SAFETY: `wide_buf` is NUL-terminated immediately above.
                unsafe { query_file_allocation_wide(wide_buf.as_ptr()) }
            };
            #[cfg(not(windows))]
            let alloc = {
                file_path.push(e.raw_name_os());
                let alloc = query_file_allocation(&file_path);
                file_path.pop();
                alloc
            };

            match alloc {
                FileAllocation::Measured { allocated, link } => {
                    tracker.record_file(e.size, allocated, link);
                }
                #[cfg(any(windows, test))]
                FileAllocation::CloudOnly => {
                    tracker.sample.cloud_files_skipped =
                        tracker.sample.cloud_files_skipped.saturating_add(1);
                }
                FileAllocation::SkipLink => {}
                FileAllocation::Unreadable => {
                    tracker.sample.unreadable = tracker.sample.unreadable.saturating_add(1);
                }
            }
            dir_progress += 1;
            if dir_progress >= 256 {
                progress.fetch_add(dir_progress, Ordering::Relaxed);
                dir_progress = 0;
            }
        });
        if res.is_err() && !cancelled_in_dir && !cancel.load(Ordering::Relaxed) {
            tracker.sample.unreadable = tracker.sample.unreadable.saturating_add(1);
        }
    });

    if dir_progress > 0 {
        progress.fetch_add(dir_progress, Ordering::Relaxed);
    }
    if cancelled_in_dir || cancel.load(Ordering::Relaxed) || subdirs.is_empty() {
        return;
    }
    if subdirs.len() == 1 {
        let sub = subdirs.pop().unwrap();
        drop(subdirs);
        walk_disk_space_dir(&sub, trackers, cancel, progress);
        return;
    }

    subdirs
        .into_par_iter()
        .for_each(|sub| walk_disk_space_dir(&sub, trackers, cancel, progress));
}

/// Measures allocated disk space and hard-link sharing for `root` on demand.
///
/// Bounded to `root`, cancellable via `cancel`, updates `progress` with the
/// count of files checked, never follows junctions/symlinks, and never
/// hydrates cloud-only placeholders.
pub fn sample_disk_space(
    root: &Path,
    cancel: &AtomicBool,
    progress: &std::sync::atomic::AtomicU64,
) -> DiskSpaceSample {
    if cancel.load(Ordering::Relaxed) {
        return HardLinkTracker::default().finish(true);
    }
    match inspect_path_kind(root) {
        PathKind::Link => {
            let mut tracker = HardLinkTracker::default();
            tracker.sample.root_issue = Some(DiskSpaceRootIssue::Link);
            return tracker.finish(false);
        }
        PathKind::NotFound => {
            let mut tracker = HardLinkTracker::default();
            tracker.sample.root_issue = Some(DiskSpaceRootIssue::NotFound);
            return tracker.finish(false);
        }
        PathKind::Unreadable(_) => {
            let mut tracker = HardLinkTracker::default();
            tracker.sample.root_issue = Some(DiskSpaceRootIssue::Unreadable);
            return tracker.finish(false);
        }
        PathKind::Dir | PathKind::File(_) => {}
    }

    let trackers = WorkerTrackers::new();
    walk_disk_space_dir(root, &trackers, cancel, progress);
    trackers
        .into_merged()
        .finish(cancel.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Uninstall command lines as Windows lists them, split as Windows runs
    /// them: quoted, unquoted with spaces, an unquoted path whose earlier
    /// words happen to name a file, MsiExec, rundll32.
    #[test]
    fn splits_uninstall_commands_as_windows_runs_them() {
        let files = [
            r"C:\Program Files\Foo\unins000.exe",
            r"C:\Program Files\My.exe Tools\unins.exe",
            r"C:\Program Files\My.exe",
            r"C:\Program Files\My App\uninstall.bat",
            r"C:\Program Files\My App\uninstall.cmd",
            r"C:\Program Files\My App\remove.exe",
            r"C:\Program Files\My  App\unins.bat",
            r"C:\Program.exe",
            r"C:\Apps\Tool\remove.exe",
            r"C:\Apps\Tool\remove",
        ];
        let is_file = |p: &str| files.iter().any(|f| f.eq_ignore_ascii_case(p));
        let cases: [(&str, &str, &str); 18] = [
            (
                r#""C:\Program Files\Foo\unins000.exe" /SILENT"#,
                r"C:\Program Files\Foo\unins000.exe",
                "/SILENT",
            ),
            (
                r"C:\Program Files\Foo\unins000.exe /x",
                r"C:\Program Files\Foo\unins000.exe",
                "/x",
            ),
            // Two existing explicit executable paths are ambiguous.
            (r"C:\Program Files\My.exe Tools\unins.exe /u", "", ""),
            // Gone: Windows would run C:\Program.exe here. Mopper names the gone one.
            (
                r"C:\Program Files\Bar\uninstall.exe",
                r"C:\Program Files\Bar\uninstall.exe",
                "",
            ),
            // Unquoted .bat / .cmd with spaces: planted C:\Program.exe and My.exe must not hijack it.
            (
                r"C:\Program Files\My App\uninstall.bat /quiet",
                r"C:\Program Files\My App\uninstall.bat",
                "/quiet",
            ),
            (
                r"C:\Program Files\My App\uninstall.cmd /quiet",
                r"C:\Program Files\My App\uninstall.cmd",
                "/quiet",
            ),
            // Tab-separated .exe arguments: planted prefix .exe must not hijack it.
            (
                "C:\\Program Files\\My App\\remove.exe\t/S",
                r"C:\Program Files\My App\remove.exe",
                "/S",
            ),
            // Consecutive spaces inside the path and mixed spaces/tabs before arguments.
            (
                "C:\\Program Files\\My  App\\unins.bat  \t /quiet",
                r"C:\Program Files\My  App\unins.bat",
                "/quiet",
            ),
            // Extensionless deeper uninstaller: longest-first .exe probing beats planted C:\Program.exe.
            (
                r"C:\Program Files\My App\remove /S",
                r"C:\Program Files\My App\remove.exe",
                "/S",
            ),
            // No .exe named: as Windows does, .exe added.
            (
                r"C:\Apps\Tool\remove --all",
                r"C:\Apps\Tool\remove.exe",
                "--all",
            ),
            (
                "MsiExec.exe /X{11111111-2222-3333-4444-555555555555}",
                "MsiExec.exe",
                "/X{11111111-2222-3333-4444-555555555555}",
            ),
            (
                "rundll32.exe shell32.dll,Control_RunDLL",
                "rundll32.exe",
                "shell32.dll,Control_RunDLL",
            ),
            (
                r"  C:\Gone\Setup.EXE  --uninstall --force ",
                r"C:\Gone\Setup.EXE",
                "--uninstall --force",
            ),
            (
                "C:\\Gone\\Setup.EXE\t\t--uninstall",
                r"C:\Gone\Setup.EXE",
                "--uninstall",
            ),
            ("nothing here", "nothing", "here"),
            (r#""C:\unterminated quote"#, r"C:\unterminated quote", ""),
            (
                r"C:\Program Files (x86)\Zzq\unins.exe",
                r"C:\Program Files (x86)\Zzq\unins.exe",
                "",
            ),
            ("   \t  ", "", ""),
        ];
        for (cmd, prog, args) in cases {
            assert_eq!(
                split_command_with(cmd, is_file),
                (prog.to_string(), args.to_string()),
                "{cmd}"
            );
        }

        assert_eq!(
            split_command_with(r"C:\Tool.exe data.msi", |_| true),
            (String::new(), String::new())
        );
        // End-to-end filesystem check with split_command against planted prefix .exe.
        let dir =
            std::env::temp_dir().join(format!("mopper-split-cmd-test-{}", std::process::id()));
        let app_dir = dir.join("My App");
        std::fs::create_dir_all(&app_dir).unwrap();
        let planted = dir.join("My.exe");
        let bat = app_dir.join("uninstall.bat");
        let exe = app_dir.join("unins.exe");
        std::fs::write(&planted, b"").unwrap();
        std::fs::write(&bat, b"").unwrap();
        std::fs::write(&exe, b"").unwrap();

        let bat_s = bat.to_string_lossy().into_owned();
        let exe_s = exe.to_string_lossy().into_owned();
        assert_eq!(
            split_command(&format!("{bat_s} /quiet")),
            (bat_s, "/quiet".to_string())
        );
        assert_eq!(
            split_command(&format!("{exe_s}\t/S")),
            (exe_s, "/S".to_string())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_bare_uninstaller_names_in_system_dirs() {
        let existing = [
            r"C:\Windows\System32\MsiExec.exe",
            r"C:\Windows\System32\rundll32.exe",
            r"C:\Windows\explorer.exe",
            // Planted files in CWD / Downloads must never be returned.
            "MsiExec.exe",
            "rundll32.exe",
            "planted.exe",
        ];
        let is_file = |p: &str| existing.iter().any(|f| f.eq_ignore_ascii_case(p));
        let sys = Some(r"C:\Windows\System32");
        let win = Some(r"C:\Windows");

        assert_eq!(
            resolve_uninstaller_exe_with("MsiExec.exe", sys, win, is_file),
            Ok(r"C:\Windows\System32\MsiExec.exe".to_string())
        );
        assert_eq!(
            resolve_uninstaller_exe_with("MsiExec", sys, win, is_file),
            Ok(r"C:\Windows\System32\MsiExec.exe".to_string())
        );
        assert_eq!(
            resolve_uninstaller_exe_with("rundll32.exe", sys, win, is_file),
            Ok(r"C:\Windows\System32\rundll32.exe".to_string())
        );
        assert_eq!(
            resolve_uninstaller_exe_with("rundll32", sys, win, is_file),
            Ok(r"C:\Windows\System32\rundll32.exe".to_string())
        );
        assert_eq!(
            resolve_uninstaller_exe_with("explorer.exe", sys, win, is_file),
            Ok(r"C:\Windows\explorer.exe".to_string())
        );
    }

    #[test]
    fn rejects_unknown_bare_and_relative_uninstaller_paths() {
        let existing = [
            r"C:\Windows\System32\MsiExec.exe",
            "planted.exe",
            r".\planted.exe",
            r"..\planted.exe",
            r"sub\planted.exe",
            r"C:planted.exe",
        ];
        let is_file = |p: &str| existing.iter().any(|f| f.eq_ignore_ascii_case(p));
        let sys = Some(r"C:\Windows\System32");
        let win = Some(r"C:\Windows");

        for bad in [
            "planted.exe",
            "unknown.exe",
            "unknown",
            "",
            "   ",
            ".",
            "..",
            r".\planted.exe",
            r"..\planted.exe",
            r"sub\planted.exe",
            "sub/planted.exe",
            r"C:planted.exe",
            r"\Windows\System32\MsiExec.exe",
        ] {
            assert!(
                resolve_uninstaller_exe_with(bad, sys, win, is_file).is_err(),
                "expected {bad:?} to fail closed"
            );
        }
        // Missing OS directories must also fail closed for bare names.
        assert!(resolve_uninstaller_exe_with("MsiExec.exe", None, None, is_file).is_err());
    }

    #[test]
    fn preserves_absolute_uninstaller_paths() {
        let is_file = |_: &str| false;
        let sys = Some(r"C:\Windows\System32");
        let win = Some(r"C:\Windows");
        for abs in [
            r"C:\Program Files\Foo\unins000.exe",
            r"D:/Apps/Bar/uninstall.exe",
            r"\\server\share\unins.exe",
            r"\\?\C:\Program Files\Foo\unins000.exe",
        ] {
            assert_eq!(
                resolve_uninstaller_exe_with(abs, sys, win, is_file),
                Ok(abs.to_string())
            );
        }
    }

    #[test]
    fn resolves_win_tools_to_expected_system_dirs() {
        let win = Some(r"C:\Windows");
        let sys = Some(r"C:\Windows\System32");
        let cases = [
            (
                WinTool::StorageSettings,
                r"C:\Windows\explorer.exe",
                Some("ms-settings:storagesense"),
            ),
            (
                WinTool::RecycleBin,
                r"C:\Windows\explorer.exe",
                Some("shell:RecycleBinFolder"),
            ),
            (
                WinTool::SystemProtection,
                r"C:\Windows\System32\SystemPropertiesProtection.exe",
                None,
            ),
            (
                WinTool::PerformanceOptions,
                r"C:\Windows\System32\SystemPropertiesPerformance.exe",
                None,
            ),
            (
                WinTool::InstalledApps,
                r"C:\Windows\explorer.exe",
                Some("ms-settings:appsfeatures"),
            ),
        ];
        for (tool, expected_exe, expected_arg) in cases {
            let (root, program, arg) = tool_spec(tool);
            assert_eq!(
                resolve_system_binary_with(root, program, win, sys),
                Ok(expected_exe.to_string())
            );
            assert_eq!(arg, expected_arg);
            // Fails closed when the required OS directory is missing.
            assert!(resolve_system_binary_with(root, program, None, None).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn resolves_real_windows_system_binaries() {
        let win_dir = win::windows_dir().expect("GetWindowsDirectoryW");
        let sys_dir = win::system_dir().expect("GetSystemDirectoryW");
        assert!(Path::new(&win_dir).is_absolute());
        assert!(Path::new(&sys_dir).is_absolute());

        let explorer = win::resolve_system_binary(SystemRoot::Windows, "explorer.exe").unwrap();
        assert!(
            explorer.is_file(),
            "expected explorer.exe at {}",
            explorer.display()
        );

        let msi =
            resolve_uninstaller_exe_with("MsiExec.exe", Some(&sys_dir), Some(&win_dir), |p| {
                Path::new(p).is_file()
            })
            .unwrap();
        assert!(msi.to_lowercase().ends_with(r"\system32\msiexec.exe"));
        assert!(Path::new(&msi).is_file());

        let rundll =
            resolve_uninstaller_exe_with("rundll32.exe", Some(&sys_dir), Some(&win_dir), |p| {
                Path::new(p).is_file()
            })
            .unwrap();
        assert!(rundll.to_lowercase().ends_with(r"\system32\rundll32.exe"));
        assert!(Path::new(&rundll).is_file());

        // Unknown bare name fails closed even if called against real OS dirs.
        assert!(resolve_uninstaller_exe_with(
            "mopper_nonexistent_planted_binary.exe",
            Some(&sys_dir),
            Some(&win_dir),
            |p| Path::new(p).is_file()
        )
        .is_err());
    }

    #[test]
    fn expands_variables_as_windows_does() {
        std::env::set_var("MOPPER_TEST_ZZQ", r"C:\Zzq");
        assert_eq!(
            expand_vars(r"%MOPPER_TEST_ZZQ%\unins.exe /x"),
            r"C:\Zzq\unins.exe /x"
        );
        assert_eq!(
            expand_vars("100% sure %MOPPER_TEST_ZZQ%"),
            r"100% sure C:\Zzq"
        );
        assert_eq!(
            expand_vars("%MOPPER_TEST_UNSET_ZZQ%\\a %%"),
            "%MOPPER_TEST_UNSET_ZZQ%\\a %%"
        );
        assert_eq!(expand_vars("%"), "%");
    }

    #[test]
    fn knows_a_windows_installer_product_code() {
        assert!(is_product_code("{11111111-2222-3333-4444-55555555AAAA}"));
        assert!(is_product_code("{a1b2c3d4-e5f6-a7b8-c9d0-e1f2a3b4c5d6}"));
        for no in [
            "11111111-2222-3333-4444-555555555555",
            "{11111111-2222-3333-4444-55555555555}",
            "{1111111-12222-3333-4444-555555555555}",
            "{11111111-2222-3333-4444-55555555555G}",
            "Zzq Paint",
            "",
        ] {
            assert!(!is_product_code(no), "{no}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn uninstall_command_returns_already_removed_when_marker_missing() {
        let marker = std::env::temp_dir().join(format!(
            "mopper-already-removed-marker-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&marker);
        let entry = AppEntry {
            machine: false,
            key: marker.display().to_string(),
        };
        assert_eq!(uninstall_command(&entry), Err(NotStarted::AlreadyRemoved));

        std::fs::write(&marker, b"installed").unwrap();
        let cmd = uninstall_command(&entry).expect("existing marker should yield a command");
        assert!(cmd.contains(&entry.key), "{cmd}");
        std::fs::remove_file(&marker).unwrap();
        assert_eq!(uninstall_command(&entry), Err(NotStarted::AlreadyRemoved));
    }

    /// The real thing on Windows: an entry in this user's installed-programs
    /// list whose uninstaller removes the entry. Mopper lists it as one you
    /// can uninstall, reads the command Settings would run, starts it, and
    /// sees Windows stop listing it. Also: NoRemove is respected, an MSI
    /// product is uninstalled with msiexec, and a missing uninstaller says so.
    #[cfg(windows)]
    #[test]
    fn starts_a_real_uninstaller_and_sees_the_entry_go() {
        use winreg::enums::*;
        // Spelled as installed_apps reads it, so the entries compare equal.
        const BASE: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
        struct Gone(String);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = winreg::RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&self.0);
            }
        }
        let hkcu = winreg::RegKey::predef(HKEY_CURRENT_USER);
        let make = |name: &str, values: &[(&str, &str)], dwords: &[(&str, u32)]| {
            let key = format!(r"{BASE}\{name}");
            let (k, _) = hkcu.create_subkey(&key).unwrap();
            values
                .iter()
                .for_each(|(n, v)| k.set_value(n, &v.to_string()).unwrap());
            dwords.iter().for_each(|(n, v)| k.set_value(n, v).unwrap());
            (
                AppEntry {
                    machine: false,
                    key: key.clone(),
                },
                Gone(key),
            )
        };
        let pid = std::process::id();
        let name = format!("MopperTest-{pid}");
        let remove = format!(r#""%SystemRoot%\System32\reg.exe" delete "HKCU\{BASE}\{name}" /f"#);
        let (entry, _gone) = make(
            &name,
            &[
                ("DisplayName", &name),
                ("Publisher", "Mopper tests"),
                ("UninstallString", &remove),
            ],
            &[],
        );

        let listed = installed_apps().into_iter().find(|a| a.name == name);
        let cmd = uninstall_command(&entry);
        eprintln!(
            "REAL UNINSTALL: listed {:?}; command {cmd:?}",
            listed.as_ref().map(|a| (a.removable, &a.entry))
        );
        let listed = listed.expect("Windows lists the test entry");
        assert!(listed.removable && listed.entry.as_ref() == Some(&entry));
        let cmd = cmd.unwrap();
        assert!(
            !cmd.contains('%') && cmd.to_lowercase().contains(r"\system32\reg.exe"),
            "{cmd}"
        );
        assert!(still_listed(&entry));
        let proc = start_uninstaller(&cmd)
            .unwrap()
            .expect("ShellExecuteExW returned a process handle");
        let start = std::time::Instant::now();
        while still_listed(&entry) {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(60),
                "the uninstaller never removed the entry"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        while !proc.has_exited() {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(60),
                "the uninstaller process never exited"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(uninstall_command(&entry), Err(NotStarted::AlreadyRemoved));

        let (kept, _g1) = make(
            &format!("MopperTest-{pid}-kept"),
            &[("DisplayName", "Kept"), ("UninstallString", "x.exe")],
            &[("NoRemove", 1)],
        );
        assert_eq!(
            uninstall_command(&kept),
            Err(NotStarted::Failed(crate::errors::UserError::plain(
                "Windows marks it as one that can't be removed."
            )))
        );
        assert!(!installed_apps()
            .into_iter()
            .any(|a| a.name == "Kept" && a.removable));

        let code =
            "{0A1B2C3D-0000-4000-8000-00000000ZZQ0}".replace("ZZQ", &format!("{:03}", pid % 1000));
        let (msi, _g2) = make(
            &code,
            &[
                ("DisplayName", "Zzq MSI"),
                ("UninstallString", "MsiExec.exe /I{whatever}"),
            ],
            &[("WindowsInstaller", 1)],
        );
        let msi_cmd = uninstall_command(&msi).unwrap();
        assert!(
            msi_cmd.to_lowercase().ends_with(&format!(
                r#"\system32\msiexec.exe" /x {}"#,
                code.to_lowercase()
            )),
            "{msi_cmd}"
        );

        let (missing, _g3) = make(
            &format!("MopperTest-{pid}-missing"),
            &[
                ("DisplayName", "Missing"),
                ("UninstallString", r"C:\MopperTestNowhere\unins000.exe /x"),
            ],
            &[],
        );
        match start_uninstaller(&uninstall_command(&missing).unwrap()) {
            Err(NotStarted::Failed(why)) => {
                assert_eq!(
                    why.message(),
                    "The uninstaller Windows lists isn't there any more."
                );
                assert!(
                    !why.message().contains("unins000.exe"),
                    "missing path leaked into default message: {}",
                    why.message()
                );
                assert!(
                    why.technical().is_some_and(|t| t.contains("unins000.exe")),
                    "missing path should be preserved in technical details: {why:?}"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn resolve_uninstaller_exe_keeps_path_details_in_technical() {
        let rel_err = resolve_uninstaller_exe_with(
            r"relative\unins000.exe",
            Some(r"C:\Windows\System32"),
            Some(r"C:\Windows"),
            |_| false,
        )
        .unwrap_err();
        assert!(!rel_err.message().contains("unins000.exe"));
        assert_eq!(rel_err.technical(), Some(r"relative\unins000.exe"));

        let missing_bare = resolve_uninstaller_exe_with(
            "custom_unins.exe",
            Some(r"C:\Windows\System32"),
            Some(r"C:\Windows"),
            |_| false,
        )
        .unwrap_err();
        assert!(!missing_bare.message().contains("custom_unins.exe"));
        assert_eq!(missing_bare.technical(), Some("custom_unins.exe"));
    }

    /// `start_uninstaller` returns a process handle whose `has_exited()`
    /// transitions from `false` to `true` after the launched command exits.
    #[cfg(windows)]
    #[test]
    fn uninstaller_process_reports_exit_after_command_finishes() {
        let cmd = expand_vars(r#""%SystemRoot%\System32\PING.EXE" -n 3 127.0.0.1"#);
        let proc = start_uninstaller(&cmd)
            .unwrap()
            .expect("ShellExecuteExW returned a process handle");
        assert!(
            !proc.has_exited(),
            "process should still be running right after launch"
        );
        let start = std::time::Instant::now();
        while !proc.has_exited() {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(15),
                "test process never exited"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(proc.has_exited());
    }

    #[test]
    fn within() {
        assert!(is_within(
            Path::new(r"C:\Users\A\AppData"),
            Path::new(r"c:\users")
        ));
        assert!(!is_within(Path::new(r"C:\Users2"), Path::new(r"C:\Users")));
        assert!(is_within(Path::new(r"C:\Windows"), Path::new(r"C:\")));
        assert!(is_within(Path::new(r"C:\Users"), Path::new(r"C:\Users\")));
        assert!(is_within_norm(r"c:\users\a\appdata", r"c:\users"));
        assert!(!is_within_norm(r"c:\users2", r"c:\users"));
        assert!(is_within_norm(r"c:\windows", r"c:\"));
        assert!(is_within_norm(r"c:\users", r"c:\users"));
    }

    /// What each kind of fixed drive is treated as (decision 7: only
    /// internal drives are read without asking).
    #[test]
    fn classifies_fixed_drives() {
        use DriveKind::*;
        type Case = (&'static str, Option<i32>, Option<bool>, bool, DriveKind);
        let cases: [Case; 24] = [
            ("bus unknown, system drive", None, None, true, Internal),
            ("bus unknown, other drive", None, None, false, Removable),
            (
                "bus unknown, other drive, hot-plug said no",
                None,
                Some(false),
                false,
                Removable,
            ),
            (
                "FireWire (1394)",
                Some(bus::IEEE1394),
                Some(false),
                false,
                Removable,
            ),
            ("USB", Some(bus::USB), Some(false), false, Removable),
            ("SD card", Some(bus::SD), None, false, Removable),
            ("MMC", Some(bus::MMC), None, false, Removable),
            (
                "NVMe, hot-pluggable (Thunderbolt/USB4 enclosure)",
                Some(bus::NVME),
                Some(true),
                false,
                Removable,
            ),
            (
                "NVMe, not hot-pluggable",
                Some(bus::NVME),
                Some(false),
                false,
                Internal,
            ),
            (
                "NVMe, hot-plug unknown, other drive",
                Some(bus::NVME),
                None,
                false,
                Removable,
            ),
            (
                "NVMe, hot-plug unknown, system drive",
                Some(bus::NVME),
                None,
                true,
                Internal,
            ),
            (
                "NVMe system drive in a hot-plug slot",
                Some(bus::NVME),
                Some(true),
                true,
                Internal,
            ),
            (
                "SATA on a hot-plug port",
                Some(bus::SATA),
                Some(true),
                false,
                Internal,
            ),
            ("SAS", Some(bus::SAS), None, false, Internal),
            ("SCSI", Some(bus::SCSI), None, false, Internal),
            ("RAID", Some(bus::RAID), None, false, Internal),
            ("Storage Spaces", Some(bus::SPACES), None, false, Internal),
            (
                "virtual machine's own disk",
                Some(bus::VIRTUAL),
                None,
                false,
                Internal,
            ),
            (
                "Windows answered 'unknown bus'",
                Some(bus::UNKNOWN),
                Some(false),
                false,
                Removable,
            ),
            (
                "iSCSI (storage network)",
                Some(bus::ISCSI),
                Some(false),
                false,
                Removable,
            ),
            (
                "Fibre Channel (storage network)",
                Some(bus::FIBRE),
                Some(false),
                false,
                Removable,
            ),
            (
                "disk image file (VHD)",
                Some(bus::FILE_BACKED_VIRTUAL),
                Some(false),
                false,
                Removable,
            ),
            (
                "a bus newer than Mopper knows",
                Some(20),
                Some(false),
                false,
                Removable,
            ),
            (
                "USB system drive (Windows started from USB)",
                Some(bus::USB),
                Some(true),
                true,
                Internal,
            ),
        ];
        for (what, b, hp, sys, want) in cases {
            let got = fixed_disk_kind(b, hp, sys);
            eprintln!("CLASSIFY {what:<50} bus={b:?} hotplug={hp:?} system={sys} -> {got:?}");
            assert_eq!(got, want, "{what}");
        }
    }

    /// Known folders on other drives or network shares are left out until
    /// the user opts in to that drive.
    #[test]
    fn known_folders_on_other_drives_wait_for_consent() {
        let dirs = KnownDirs {
            local_appdata: Some(r"C:\Users\A\AppData\Local".into()),
            appdata: Some(r"\\server\profiles\A\AppData\Roaming".into()),
            temp: Some(r"E:\Temp".into()),
            windir: Some(r"C:\Windows".into()),
            ..Default::default()
        };
        let c = dirs.only_on(&[r"C:\".into()]);
        eprintln!("ONLY ON C: {c:?}");
        assert_eq!(
            c.local_appdata.as_deref(),
            Some(Path::new(r"C:\Users\A\AppData\Local"))
        );
        assert_eq!(c.windir.as_deref(), Some(Path::new(r"C:\Windows")));
        assert!(c.appdata.is_none() && c.temp.is_none());
        let e = dirs.only_on(&[r"E:\".into()]);
        eprintln!("ONLY ON E: {e:?}");
        assert_eq!(e.temp.as_deref(), Some(Path::new(r"E:\Temp")));
        assert!(e.local_appdata.is_none() && e.appdata.is_none() && e.windir.is_none());
        assert!(dirs.only_on(&[]).is_empty());
        // The share has no drive to opt in to, so it is reported instead.
        let off = dirs.outside(&[r"C:\".into(), r"E:\".into()]);
        eprintln!("ON NO DRIVE: {off:?}");
        assert_eq!(
            off,
            vec![(
                "AppData\\Roaming",
                PathBuf::from(r"\\server\profiles\A\AppData\Roaming")
            )]
        );
    }

    #[test]
    fn locallow_appdata_respects_drive_consent() {
        let dirs = KnownDirs {
            local_appdata: Some(r"C:\Users\A\AppData\Local".into()),
            locallow_appdata: Some(r"E:\Users\A\AppData\LocalLow".into()),
            ..Default::default()
        };
        let c = dirs.only_on(&[r"C:\".into()]);
        assert!(c.locallow_appdata.is_none());
        let e = dirs.only_on(&[r"E:\".into()]);
        assert_eq!(
            e.locallow_appdata.as_deref(),
            Some(Path::new(r"E:\Users\A\AppData\LocalLow"))
        );
        assert!(!e.is_empty());
        assert_eq!(
            dirs.expand("LOCALAPPDATALOW"),
            Some(Path::new(r"E:\Users\A\AppData\LocalLow"))
        );
    }

    #[test]
    fn personal_folders_respect_drive_consent_in_only_on() {
        let dirs = KnownDirs {
            userprofile: Some(r"C:\Users\Alex".into()),
            downloads: Some(r"C:\Users\Alex\Downloads".into()),
            desktop: Some(r"C:\Users\Alex\OneDrive\Desktop".into()),
            documents: Some(r"C:\Users\Alex\OneDrive\Documents".into()),
            pictures: Some(r"D:\Photos\Pictures".into()),
            videos: Some(r"\\nas\media\Videos".into()),
            music: Some(r"E:\Music".into()),
            ..Default::default()
        };
        let c = dirs.only_on(&[r"C:\".into()]);
        assert_eq!(
            c.downloads.as_deref(),
            Some(Path::new(r"C:\Users\Alex\Downloads"))
        );
        assert_eq!(
            c.desktop.as_deref(),
            Some(Path::new(r"C:\Users\Alex\OneDrive\Desktop"))
        );
        assert_eq!(
            c.documents.as_deref(),
            Some(Path::new(r"C:\Users\Alex\OneDrive\Documents"))
        );
        assert!(c.pictures.is_none());
        assert!(c.videos.is_none());
        assert!(c.music.is_none());

        let d = dirs.only_on(&[r"D:\".into()]);
        assert_eq!(
            d.pictures.as_deref(),
            Some(Path::new(r"D:\Photos\Pictures"))
        );
        assert!(d.downloads.is_none() && d.documents.is_none() && d.videos.is_none());
        assert!(!d.is_empty());

        assert!(dirs.only_on(&[]).is_empty());
    }

    /// The bus, hot-plug answer and resulting kind for this PC's drives.
    #[test]
    fn normalizes_inspect_paths_and_builds_ancestor_breadcrumbs() {
        assert_eq!(
            normalize_inspect_path(Path::new(r"\\?\C:\Users\Alex\AppData\")),
            PathBuf::from(r"C:\Users\Alex\AppData")
        );
        assert_eq!(
            normalize_inspect_path(Path::new(r"\\?\UNC\server\share\dir\")),
            PathBuf::from(r"\\server\share\dir")
        );
        assert_eq!(
            normalize_inspect_path(Path::new("C:")),
            PathBuf::from(r"C:\")
        );
        assert_eq!(
            normalize_inspect_path(Path::new(r"C:\")),
            PathBuf::from(r"C:\")
        );
        assert_eq!(
            normalize_inspect_path(Path::new("/tmp/a/b/")),
            PathBuf::from("/tmp/a/b")
        );
        assert_eq!(normalize_inspect_path(Path::new("/")), PathBuf::from("/"));

        let win_crumbs =
            ancestor_paths(Path::new(r"C:\Users\Alex\AppData\Local\Blender Foundation"));
        assert_eq!(
            win_crumbs,
            vec![
                ("C:".into(), PathBuf::from(r"C:\")),
                ("Users".into(), PathBuf::from(r"C:\Users")),
                ("Alex".into(), PathBuf::from(r"C:\Users\Alex")),
                ("AppData".into(), PathBuf::from(r"C:\Users\Alex\AppData")),
                (
                    "Local".into(),
                    PathBuf::from(r"C:\Users\Alex\AppData\Local")
                ),
                (
                    "Blender Foundation".into(),
                    PathBuf::from(r"C:\Users\Alex\AppData\Local\Blender Foundation")
                ),
            ]
        );

        let unc_crumbs = ancestor_paths(Path::new(r"\\fileserver\share\team\docs"));
        assert_eq!(
            unc_crumbs,
            vec![
                (
                    r"\\fileserver\share".into(),
                    PathBuf::from(r"\\fileserver\share")
                ),
                ("team".into(), PathBuf::from(r"\\fileserver\share\team")),
                (
                    "docs".into(),
                    PathBuf::from(r"\\fileserver\share\team\docs")
                ),
            ]
        );

        let unix_crumbs = ancestor_paths(Path::new("/tmp/a/b/c"));
        assert_eq!(
            unix_crumbs,
            vec![
                ("/".into(), PathBuf::from("/")),
                ("tmp".into(), PathBuf::from("/tmp")),
                ("a".into(), PathBuf::from("/tmp/a")),
                ("b".into(), PathBuf::from("/tmp/a/b")),
                ("c".into(), PathBuf::from("/tmp/a/b/c")),
            ]
        );
    }

    #[test]
    fn classifies_store_packages_by_metadata_location_and_family() {
        let win = Some(Path::new(r"C:\Windows"));
        let meta = |full_name, location| StorePackageMeta {
            full_name,
            location,
            is_framework: false,
            is_resource_package: false,
            non_removable: false,
        };

        // User-removable Microsoft and third-party Store apps stay removable.
        assert!(is_removable_store_package(
            &meta(
                "Microsoft.WindowsCalculator_11.2405.2.0_x64__8wekyb3d8bbwe",
                Some(Path::new(
                    r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_11.2405.2.0_x64__8wekyb3d8bbwe"
                )),
            ),
            win,
        ));
        assert!(is_removable_store_package(
            &meta(
                "Microsoft.Windows.Photos_2024.11070.15005.0_x64__8wekyb3d8bbwe",
                Some(Path::new(
                    r"C:\Program Files\WindowsApps\Microsoft.Windows.Photos_2024.11070.15005.0_x64__8wekyb3d8bbwe"
                )),
            ),
            win,
        ));
        assert!(is_removable_store_package(
            &meta(
                "SpotifyAB.SpotifyMusic_1.2.3.0_x64__zpdnekdrzrea0",
                Some(Path::new(
                    r"C:\Program Files\WindowsApps\SpotifyAB.SpotifyMusic_1.2.3.0_x64__zpdnekdrzrea0"
                )),
            ),
            win,
        ));

        // Registry flags mark packages non-removable regardless of name/path.
        assert!(!is_removable_store_package(
            &StorePackageMeta {
                is_framework: true,
                ..meta(
                    "Contoso.Runtime_1.0.0.0_x64__aaaaaaaaaaaaa",
                    Some(Path::new(r"C:\Program Files\WindowsApps\Contoso.Runtime")),
                )
            },
            win,
        ));
        assert!(!is_removable_store_package(
            &StorePackageMeta {
                is_resource_package: true,
                ..meta("Contoso.App_1.0.0.0_x64__aaaaaaaaaaaaa", None)
            },
            win,
        ));
        assert!(!is_removable_store_package(
            &StorePackageMeta {
                non_removable: true,
                ..meta("Contoso.System_1.0.0.0_x64__aaaaaaaaaaaaa", None)
            },
            win,
        ));

        // Inbox components under windir (e.g. SystemApps, ImmersiveControlPanel).
        assert!(!is_removable_store_package(
            &meta(
                "Microsoft.CustomInbox_1.0.0.0_x64__cw5n1h2txyewy",
                Some(Path::new(
                    r"C:\Windows\SystemApps\Microsoft.CustomInbox_cw5n1h2txyewy"
                )),
            ),
            win,
        ));
        assert!(!is_removable_store_package(
            &meta(
                "windows.immersivecontrolpanel_10.0.2.1000_neutral_neutral_cw5n1h2txyewy",
                Some(Path::new(r"C:\Windows\ImmersiveControlPanel")),
            ),
            win,
        ));

        // Resource packages and bundle stubs identified by non-empty ResourceId.
        assert!(!is_removable_store_package(
            &meta(
                "Microsoft.WindowsCalculator_11.2405.2.0_neutral_split.scale-125_8wekyb3d8bbwe",
                Some(Path::new(
                    r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_11.2405.2.0_neutral_split.scale-125_8wekyb3d8bbwe"
                )),
            ),
            win,
        ));
        assert!(!is_removable_store_package(
            &meta(
                "SpotifyAB.SpotifyMusic_1.2.3.0_neutral_~_zpdnekdrzrea0",
                None,
            ),
            win,
        ));

        // Known Windows frameworks and non-removable system packages.
        for pkg in [
            "Microsoft.VCLibs.140.00_14.0.33519.0_x64__8wekyb3d8bbwe",
            "Microsoft.VCLibs.140.00.UWPDesktop_14.0.33728.0_x64__8wekyb3d8bbwe",
            "Microsoft.NET.Native.Framework.2.2_2.2.29512.0_x64__8wekyb3d8bbwe",
            "Microsoft.UI.Xaml.2.8_8.2310.30001.0_x64__8wekyb3d8bbwe",
            "Microsoft.WindowsAppRuntime.1.5_5001.214.1843.0_x64__8wekyb3d8bbwe",
            "Microsoft.LanguageExperiencePacken-US_22621.45.199.0_neutral__8wekyb3d8bbwe",
            "MicrosoftWindows.Client.CBS_1000.22700.1003.0_x64__cw5n1h2txyewy",
            "Microsoft.WindowsStore_22405.1401.0.0_x64__8wekyb3d8bbwe",
            "Microsoft.DesktopAppInstaller_1.23.1911.0_x64__8wekyb3d8bbwe",
            "Microsoft.SecHealthUI_1000.25992.9000.0_x64__8wekyb3d8bbwe",
        ] {
            assert!(
                !is_removable_store_package(
                    &meta(
                        pkg,
                        Some(Path::new(r"C:\Program Files\WindowsApps\placeholder"))
                    ),
                    win,
                ),
                "{pkg} should be classified non-removable"
            );
        }
    }

    #[test]
    fn resolves_indirect_store_display_names_with_safe_fallback() {
        // Plain DisplayName is trimmed and does not invoke indirect resolution.
        let mut called = false;
        assert_eq!(
            resolve_store_display_name("  Calculator  ", "WindowsCalculator", |_| {
                called = true;
                Some("Wrong".into())
            }),
            "Calculator"
        );
        assert!(!called);

        // Indirect `@`-prefixed DisplayName uses the resolved string when valid.
        let indirect = "@{Microsoft.WindowsCalculator_11.2405.2.0_x64__8wekyb3d8bbwe?ms-resource://Microsoft.WindowsCalculator/Resources/AppStoreName}";
        assert_eq!(
            resolve_store_display_name(indirect, "WindowsCalculator", |s| {
                assert_eq!(s, indirect);
                Some("  Calculator  ".into())
            }),
            "Calculator"
        );

        // Failed, empty, or still-indirect resolution falls back to package_names() id_name.
        assert_eq!(
            resolve_store_display_name(indirect, "WindowsCalculator", |_| None),
            "WindowsCalculator"
        );
        assert_eq!(
            resolve_store_display_name(indirect, "WindowsCalculator", |_| Some("   ".into())),
            "WindowsCalculator"
        );
        assert_eq!(
            resolve_store_display_name("@malformed", "WindowsCalculator", |_| {
                Some("@malformed".into())
            }),
            "WindowsCalculator"
        );
        assert_eq!(
            resolve_store_display_name("   ", "WindowsCalculator", |_| Some("Unused".into())),
            "WindowsCalculator"
        );
    }

    #[test]
    fn store_dedup_prefers_removable_over_hidden_entry() {
        let make = |name: &str, loc: &str, removable: bool| InstalledApp {
            name: name.into(),
            publisher: "Microsoft".into(),
            location: Some(PathBuf::from(loc)),
            source: AppSource::Store,
            entry: None,
            removable,
        };

        // A later removable package replaces an earlier non-removable entry with the same name.
        let mut apps = Vec::new();
        let mut index = std::collections::HashMap::new();
        push_store_app(
            &mut apps,
            &mut index,
            make(
                "Calculator",
                r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_neutral_split.scale-125",
                false,
            ),
        );
        push_store_app(
            &mut apps,
            &mut index,
            make(
                "Calculator",
                r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_x64",
                true,
            ),
        );
        assert_eq!(apps.len(), 1);
        assert!(apps[0].removable);
        assert_eq!(
            apps[0].location.as_deref(),
            Some(Path::new(
                r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_x64"
            ))
        );

        // A later non-removable package never overwrites an existing removable entry.
        push_store_app(
            &mut apps,
            &mut index,
            make(
                "calculator",
                r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_neutral_split.language-fr",
                false,
            ),
        );
        assert_eq!(apps.len(), 1);
        assert!(apps[0].removable);
        assert_eq!(
            apps[0].location.as_deref(),
            Some(Path::new(
                r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_x64"
            ))
        );

        // A second removable package with the same name keeps the first entry.
        push_store_app(
            &mut apps,
            &mut index,
            make(
                "Calculator",
                r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_x86",
                true,
            ),
        );
        assert_eq!(apps.len(), 1);
        assert_eq!(
            apps[0].location.as_deref(),
            Some(Path::new(
                r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_x64"
            ))
        );
    }

    #[test]
    fn launch_error_for_explorer_and_all_win_tools_uses_plain_english_with_fallback() {
        let raw = "os error 2: explorer.exe missing";
        let explorer_err = LaunchError::explorer(
            crate::errors::classify_message(
                raw,
                crate::errors::IoContext::LaunchTool {
                    tool: "File Explorer".into(),
                },
            ),
            r"C:\Users\Demo\Cache".into(),
        );
        assert_eq!(explorer_err.tool, "File Explorer");
        assert_eq!(explorer_err.fallback, r"C:\Users\Demo\Cache");
        assert_eq!(explorer_err.fallback_label, "Copy folder path");
        assert!(!explorer_err.error.message().contains("os error 2"));
        assert_eq!(explorer_err.error.technical(), Some(raw));

        for tool in [
            WinTool::StorageSettings,
            WinTool::RecycleBin,
            WinTool::SystemProtection,
            WinTool::PerformanceOptions,
            WinTool::InstalledApps,
        ] {
            let err = LaunchError::for_tool(
                tool,
                crate::errors::classify_message(
                    "raw spawn failure 0x80070002",
                    crate::errors::IoContext::LaunchTool {
                        tool: tool.tool_name().into(),
                    },
                ),
            );
            assert_eq!(err.tool, tool.tool_name());
            assert!(!err.fallback.is_empty());
            assert!(!err.fallback_label.is_empty());
            assert!(
                !err.error.message().contains("0x80070002"),
                "raw detail leaked for {tool:?}: {}",
                err.error.message()
            );
            assert_eq!(err.error.technical(), Some("raw spawn failure 0x80070002"));
        }
    }

    #[test]
    fn explorer_target_fallback_folder_resolves_parent_for_files_and_keeps_folders() {
        // Nested Windows file -> parent folder
        assert_eq!(
            ExplorerTarget::File(PathBuf::from(r"C:\Users\Demo\Downloads\ubuntu.iso"))
                .fallback_folder(),
            r"C:\Users\Demo\Downloads"
        );
        // Root-level Windows file -> drive root (not empty string)
        assert_eq!(
            ExplorerTarget::File(PathBuf::from(r"C:\pagefile.sys")).fallback_folder(),
            r"C:\"
        );
        // Extended \\?\ Windows files
        assert_eq!(
            ExplorerTarget::File(PathBuf::from(r"\\?\C:\Users\Demo\archive.zip")).fallback_folder(),
            r"C:\Users\Demo"
        );
        assert_eq!(
            ExplorerTarget::File(PathBuf::from(r"\\?\C:\pagefile.sys")).fallback_folder(),
            r"C:\"
        );
        // UNC files (root-level, nested, and extended \\?\UNC\)
        assert_eq!(
            ExplorerTarget::File(PathBuf::from(r"\\server\share\file.bin")).fallback_folder(),
            r"\\server\share"
        );
        assert_eq!(
            ExplorerTarget::File(PathBuf::from(r"\\server\share\dir\file.bin")).fallback_folder(),
            r"\\server\share\dir"
        );
        assert_eq!(
            ExplorerTarget::File(PathBuf::from(r"\\?\UNC\server\share\file.bin")).fallback_folder(),
            r"\\server\share"
        );
        // Unix files (nested and root-level)
        assert_eq!(
            ExplorerTarget::File(PathBuf::from("/tmp/demo/file.txt")).fallback_folder(),
            "/tmp/demo"
        );
        assert_eq!(
            ExplorerTarget::File(PathBuf::from("/file.txt")).fallback_folder(),
            "/"
        );
        // Bare relative filename falls back to normalized path rather than empty string
        assert_eq!(
            ExplorerTarget::File(PathBuf::from("notes.txt")).fallback_folder(),
            "notes.txt"
        );
        // Folder targets preserve the folder path (normalized)
        assert_eq!(
            ExplorerTarget::Folder(PathBuf::from(r"C:\Users\Demo\Downloads")).fallback_folder(),
            r"C:\Users\Demo\Downloads"
        );
        assert_eq!(
            ExplorerTarget::Folder(PathBuf::from(r"C:\Users\Demo\Downloads\")).fallback_folder(),
            r"C:\Users\Demo\Downloads"
        );
        assert_eq!(
            ExplorerTarget::Folder(PathBuf::from(r"C:\")).fallback_folder(),
            r"C:\"
        );
        assert_eq!(
            ExplorerTarget::Folder(PathBuf::from(r"\\?\C:\Users\Demo\Cache")).fallback_folder(),
            r"C:\Users\Demo\Cache"
        );
        assert_eq!(
            ExplorerTarget::Folder(PathBuf::from(r"\\server\share\")).fallback_folder(),
            r"\\server\share"
        );
        assert_eq!(
            ExplorerTarget::Folder(PathBuf::from("/tmp/demo/")).fallback_folder(),
            "/tmp/demo"
        );
    }

    #[test]
    fn collect_store_apps_skips_indirect_lookups_for_hidden_and_duplicate_families() {
        let win = Some(Path::new(r"C:\Windows"));
        let records =
            vec![
            // Non-removable framework with indirect DisplayName: must NOT call resolver.
            StorePackageRecord {
                full_name: "Microsoft.VCLibs.140.00_14.0.33519.0_x64__8wekyb3d8bbwe".into(),
                display_name: "@{Microsoft.VCLibs?ms-resource://VCLibs/Name}".into(),
                location: Some(PathBuf::from(
                    r"C:\Program Files\WindowsApps\Microsoft.VCLibs.140.00_x64",
                )),
                is_framework: true,
                is_resource_package: false,
                non_removable: false,
            },
            // Inbox package under WINDIR with indirect DisplayName: must NOT call resolver.
            StorePackageRecord {
                full_name: "Microsoft.Windows.Search_1.14.0.0_neutral_neutral_cw5n1h2txyewy".into(),
                display_name: "@{Microsoft.Windows.Search?ms-resource://Search/Name}".into(),
                location: Some(PathBuf::from(r"C:\Windows\SystemApps\Microsoft.Windows.Search")),
                is_framework: false,
                is_resource_package: false,
                non_removable: false,
            },
            // Non-removable resource package enumerated BEFORE its main removable package,
            // with a plain DisplayName that collides with the main package's resolved name.
            StorePackageRecord {
                full_name:
                    "Microsoft.WindowsCalculator_11.2405.2.0_neutral_split.scale-125_8wekyb3d8bbwe"
                        .into(),
                display_name: "  Calculator  ".into(),
                location: Some(PathBuf::from(
                    r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_scale125",
                )),
                is_framework: false,
                is_resource_package: true,
                non_removable: false,
            },
            // Main removable package: MUST resolve indirect name and replace the colliding hidden entry.
            StorePackageRecord {
                full_name: "Microsoft.WindowsCalculator_11.2405.2.0_x64__8wekyb3d8bbwe".into(),
                display_name: "@{Microsoft.WindowsCalculator?ms-resource://Calc/AppName}".into(),
                location: Some(PathBuf::from(
                    r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_x64",
                )),
                is_framework: false,
                is_resource_package: false,
                non_removable: false,
            },
            // Duplicate removable package in the same family (different case & arch):
            // must NOT call resolver and must NOT replace the first removable entry.
            StorePackageRecord {
                full_name: "microsoft.windowscalculator_11.2405.2.0_x86__8wekyb3d8bbwe".into(),
                display_name: "@{Microsoft.WindowsCalculator?ms-resource://Calc/AppNameX86}".into(),
                location: Some(PathBuf::from(
                    r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_x86",
                )),
                is_framework: false,
                is_resource_package: false,
                non_removable: false,
            },
            // Non-removable package with plain DisplayName is trimmed without indirect lookup.
            StorePackageRecord {
                full_name: "Microsoft.WindowsStore_22405.1401.0.0_x64__8wekyb3d8bbwe".into(),
                display_name: "  Microsoft Store  ".into(),
                location: Some(PathBuf::from(
                    r"C:\Program Files\WindowsApps\Microsoft.WindowsStore_x64",
                )),
                is_framework: false,
                is_resource_package: false,
                non_removable: true,
            },
            // Removable package whose indirect lookup fails falls back to id_name.
            StorePackageRecord {
                full_name: "Contoso.NotePadPro_1.0.0.0_x64__abcde12345678".into(),
                display_name: "@{Contoso.NotePadPro?ms-resource://Missing}".into(),
                location: Some(PathBuf::from(
                    r"C:\Program Files\WindowsApps\Contoso.NotePadPro_x64",
                )),
                is_framework: false,
                is_resource_package: false,
                non_removable: false,
            },
        ];

        let indirect_calls: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let apps = collect_store_apps(records, win, |src| {
            indirect_calls.lock().unwrap().push(src.to_string());
            if src.contains("WindowsCalculator") {
                Some("Calculator".into())
            } else {
                None
            }
        });

        // Only the two unique removable packages with `@`-prefixed names triggered resolution.
        let mut calls = indirect_calls.into_inner().unwrap();
        calls.sort();
        assert_eq!(
            calls,
            vec![
                "@{Contoso.NotePadPro?ms-resource://Missing}",
                "@{Microsoft.WindowsCalculator?ms-resource://Calc/AppName}",
            ]
        );

        // Calculator was replaced by the removable main package with exact localized name.
        let calc = apps.iter().find(|a| a.name == "Calculator").unwrap();
        assert!(calc.removable);
        assert_eq!(
            calc.location.as_deref(),
            Some(Path::new(
                r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_x64"
            ))
        );

        // Failed indirect lookup fell back to id_name.
        let notepad = apps.iter().find(|a| a.name == "NotePadPro").unwrap();
        assert!(notepad.removable);

        // Plain non-`@` DisplayName on a non-removable package was trimmed.
        let store = apps.iter().find(|a| a.name == "Microsoft Store").unwrap();
        assert!(!store.removable);

        // Hidden framework package fell back to id_name and retains publisher + location
        // so leftovers::OwnerIndex still protects its folder.
        let vclibs = apps.iter().find(|a| a.name == "VCLibs.140.00").unwrap();
        assert!(!vclibs.removable);
        assert_eq!(vclibs.publisher, "Microsoft");
        let owner_index = crate::leftovers::OwnerIndex::new(&apps);
        assert!(owner_index
            .owner(
                Path::new(r"C:\Program Files\WindowsApps\Microsoft.VCLibs.140.00_x64"),
                "Microsoft.VCLibs.140.00_x64",
            )
            .is_some());
    }

    #[test]
    fn collect_store_apps_benchmarks_indirect_lookups_and_dedup_reduction() {
        let win = Some(Path::new(r"C:\Windows"));
        let mut records: Vec<StorePackageRecord> = Vec::with_capacity(250);

        // 45 unique removable apps (each with 1 duplicate architecture = 90 removable entries).
        for i in 0..45 {
            for arch in ["x64", "x86"] {
                records.push(StorePackageRecord {
                    full_name: format!("Contoso.App{i}_1.0.0.0_{arch}__8wekyb3d8bbwe"),
                    display_name: format!("@{{Contoso.App{i}?ms-resource://App{i}/DisplayName}}"),
                    location: Some(PathBuf::from(format!(
                        r"C:\Program Files\WindowsApps\Contoso.App{i}_{arch}"
                    ))),
                    is_framework: false,
                    is_resource_package: false,
                    non_removable: false,
                });
            }
        }
        // 90 resource packages for those apps (2 per app, non-removable).
        for i in 0..45 {
            for res in ["split.scale-100", "split.language-en"] {
                records.push(StorePackageRecord {
                    full_name: format!("Contoso.App{i}_1.0.0.0_neutral_{res}_8wekyb3d8bbwe"),
                    display_name: format!("@{{Contoso.App{i}?ms-resource://App{i}/DisplayName}}"),
                    location: Some(PathBuf::from(format!(
                        r"C:\Program Files\WindowsApps\Contoso.App{i}_{res}"
                    ))),
                    is_framework: false,
                    is_resource_package: true,
                    non_removable: false,
                });
            }
        }
        // 70 framework / inbox system packages (non-removable).
        for i in 0..70 {
            records.push(StorePackageRecord {
                full_name: format!("Microsoft.VCLibs.{i}_14.0.0.0_x64__8wekyb3d8bbwe"),
                display_name: format!("@{{Microsoft.VCLibs.{i}?ms-resource://VCLibs/Name}}"),
                location: Some(PathBuf::from(format!(
                    r"C:\Windows\SystemApps\Microsoft.VCLibs.{i}"
                ))),
                is_framework: true,
                is_resource_package: false,
                non_removable: false,
            });
        }
        assert_eq!(records.len(), 250);

        // Baseline simulation: resolve indirect strings before filtering, linear-scan dedup.
        let mut baseline_indirect_calls = 0usize;
        let mut baseline_dedup_comparisons = 0usize;
        let mut baseline_out: Vec<InstalledApp> = Vec::new();
        for pkg in &records {
            let Some((publisher, id_name)) = crate::leftovers::package_names(&pkg.full_name) else {
                continue;
            };
            let name = resolve_store_display_name(&pkg.display_name, &id_name, |src| {
                baseline_indirect_calls += 1;
                Some(format!("Localized {}", src.split('?').next().unwrap_or("")))
            });
            let removable = is_removable_store_package(
                &StorePackageMeta {
                    full_name: &pkg.full_name,
                    location: pkg.location.as_deref(),
                    is_framework: pkg.is_framework,
                    is_resource_package: pkg.is_resource_package,
                    non_removable: pkg.non_removable,
                },
                win,
            );
            let app = InstalledApp {
                name,
                publisher,
                location: pkg.location.clone(),
                source: AppSource::Store,
                entry: None,
                removable,
            };
            let mut found = false;
            for existing in &mut baseline_out {
                baseline_dedup_comparisons += 1;
                if existing.name.eq_ignore_ascii_case(&app.name) {
                    if app.removable && !existing.removable {
                        *existing = app.clone();
                    }
                    found = true;
                    break;
                }
            }
            if !found {
                baseline_out.push(app);
            }
        }

        // Optimized path via collect_store_apps.
        let optimized_indirect_calls = std::sync::atomic::AtomicUsize::new(0);
        let optimized_out = collect_store_apps(records, win, |src| {
            optimized_indirect_calls.fetch_add(1, Ordering::Relaxed);
            Some(format!("Localized {}", src.split('?').next().unwrap_or("")))
        });

        // Baseline hits all 250 packages; optimized only resolves the 45 unique removable families.
        assert_eq!(baseline_indirect_calls, 250);
        assert_eq!(optimized_indirect_calls.load(Ordering::Relaxed), 45);
        assert!(baseline_dedup_comparisons > 5_000);

        // Exact same removable apps (names, publishers, and locations).
        let baseline_removable: Vec<_> = baseline_out.iter().filter(|a| a.removable).collect();
        let optimized_removable: Vec<_> = optimized_out.iter().filter(|a| a.removable).collect();
        assert_eq!(optimized_removable, baseline_removable);
        assert_eq!(optimized_removable.len(), 45);
    }

    #[test]
    fn resolve_install_location_reuses_uninstall_without_display_icon_lookup() {
        // 1. Valid InstallLocation wins without reading DisplayIcon.
        let mut icon_reads = 0usize;
        let loc = resolve_install_location(
            r"C:\Program Files\Acme",
            r#""C:\Program Files\Other\uninst.exe" /S"#,
            || {
                icon_reads += 1;
                r"C:\Program Files\IconDir\app.exe,0".into()
            },
        );
        assert_eq!(loc, Some(PathBuf::from(r"C:\Program Files\Acme")));
        assert_eq!(icon_reads, 0);

        // 2. Missing InstallLocation reuses the already-read UninstallString value
        // without issuing a DisplayIcon lookup.
        let mut icon_reads = 0usize;
        let loc = resolve_install_location("", r#""C:\Program Files\Acme\uninst.exe" /S"#, || {
            icon_reads += 1;
            r"C:\Program Files\IconDir\app.exe,0".into()
        });
        assert_eq!(loc, Some(PathBuf::from(r"C:\Program Files\Acme")));
        assert_eq!(icon_reads, 0);

        // 3. When UninstallString points to msiexec (no app dir), falls back to DisplayIcon.
        let mut icon_reads = 0usize;
        let loc = resolve_install_location(
            "",
            r"MsiExec.exe /X{12345678-1234-1234-1234-1234567890AB}",
            || {
                icon_reads += 1;
                r"C:\Program Files\Acme\acme.exe,0".into()
            },
        );
        assert_eq!(loc, Some(PathBuf::from(r"C:\Program Files\Acme")));
        assert_eq!(icon_reads, 1);

        // 4. When all three fail, returns None.
        let mut icon_reads = 0usize;
        let loc = resolve_install_location("", r"C:\Windows\System32\msiexec.exe /X{1}", || {
            icon_reads += 1;
            String::new()
        });
        assert_eq!(loc, None);
        assert_eq!(icon_reads, 1);
    }

    mod exe_dir_ascii_case_tests {
        use super::*;

        #[test]
        fn expanding_letter_before_exe_does_not_panic_or_corrupt() {
            // 'İ' (U+0130) is 2 UTF-8 bytes and lowercases to "i\u{0307}" (3 bytes).
            assert_eq!(
                exe_dir("C:\\Program Files\\\u{0130}stanbul\\app.exe"),
                Some(PathBuf::from("C:\\Program Files\\\u{0130}stanbul"))
            );
            assert_eq!(
                exe_dir("C:\\Program Files\\\u{0130}stanbul\\APP.EXE"),
                Some(PathBuf::from("C:\\Program Files\\\u{0130}stanbul"))
            );
            // Multiple 'İ's push a lowercased offset past trailing arguments and ",0".
            assert_eq!(
                exe_dir("C:\\\u{0130}\u{0130}\u{0130}\u{0130}\\App\\uninst.EXE /S"),
                Some(PathBuf::from("C:\\\u{0130}\u{0130}\u{0130}\u{0130}\\App"))
            );
            assert_eq!(
                exe_dir("C:\\\u{0130}\u{0130}\u{0130}\\App\\icon.EXE,0"),
                Some(PathBuf::from("C:\\\u{0130}\u{0130}\u{0130}\\App"))
            );
        }

        #[test]
        fn shrinking_kelvin_sign_before_exe_does_not_panic_or_truncate_dir() {
            // Kelvin sign 'K' (U+212A) is 3 UTF-8 bytes and lowercases to "k" (1 byte).
            // Slicing cmd with lower's offset can land inside a multi-byte char or drop a dir.
            assert_eq!(
                exe_dir("C:\\\u{212A}\u{212A}\\\u{212A}.EXE"),
                Some(PathBuf::from("C:\\\u{212A}\u{212A}"))
            );
            assert_eq!(
                exe_dir("C:\\\u{212A}\u{212A}\u{212A}\\Sub\\a.EXE /quiet"),
                Some(PathBuf::from("C:\\\u{212A}\u{212A}\u{212A}\\Sub"))
            );
            assert_eq!(
                exe_dir("C:\\\u{212A}\u{212A}\u{212A}\\Sub\\a.exe,0"),
                Some(PathBuf::from("C:\\\u{212A}\u{212A}\u{212A}\\Sub"))
            );
        }

        #[test]
        fn resolve_install_location_handles_case_length_changes_via_uninstall_and_display_icon() {
            // Through UninstallString with expanding 'İ', uppercase .EXE, and trailing args.
            let mut icon_reads = 0usize;
            let loc = resolve_install_location(
                "",
                "C:\\\u{0130}\u{0130}\u{0130}\u{0130}\\App\\uninst.EXE /S",
                || {
                    icon_reads += 1;
                    String::new()
                },
            );
            assert_eq!(
                loc,
                Some(PathBuf::from("C:\\\u{0130}\u{0130}\u{0130}\u{0130}\\App"))
            );
            assert_eq!(icon_reads, 0);

            // Through UninstallString with shrinking Kelvin sign 'K' and trailing args.
            let mut icon_reads = 0usize;
            let loc = resolve_install_location(
                "",
                "C:\\\u{212A}\u{212A}\u{212A}\\Sub\\uninst.EXE /S",
                || {
                    icon_reads += 1;
                    String::new()
                },
            );
            assert_eq!(
                loc,
                Some(PathBuf::from("C:\\\u{212A}\u{212A}\u{212A}\\Sub"))
            );
            assert_eq!(icon_reads, 0);

            // Through DisplayIcon fallback with expanding 'İ', uppercase .EXE, and ",0".
            let mut icon_reads = 0usize;
            let loc =
                resolve_install_location("", r"C:\Windows\System32\msiexec.exe /X{1}", || {
                    icon_reads += 1;
                    "C:\\\u{0130}\u{0130}\u{0130}\\App\\app.EXE,0".into()
                });
            assert_eq!(
                loc,
                Some(PathBuf::from("C:\\\u{0130}\u{0130}\u{0130}\\App"))
            );
            assert_eq!(icon_reads, 1);

            // Through DisplayIcon fallback with shrinking Kelvin sign 'K' and ",0".
            let mut icon_reads = 0usize;
            let loc = resolve_install_location("", r"MsiExec.exe /X{2}", || {
                icon_reads += 1;
                "C:\\\u{212A}\u{212A}\u{212A}\\Sub\\a.EXE,0".into()
            });
            assert_eq!(
                loc,
                Some(PathBuf::from("C:\\\u{212A}\u{212A}\u{212A}\\Sub"))
            );
            assert_eq!(icon_reads, 1);
        }

        #[test]
        fn preserves_quoted_windows_drive_root_and_comma_handling() {
            // Quoted path with non-ASCII chars and trailing args.
            assert_eq!(
                exe_dir("\"C:\\\u{0130}App\\\u{212A}elvin\\uninst.EXE\" /S"),
                Some(PathBuf::from("C:\\\u{0130}App\\\u{212A}elvin"))
            );
            // \windows\ entries remain filtered out.
            assert_eq!(exe_dir(r"C:\Windows\System32\msiexec.exe /X{1}"), None);
            // Drive-root executables remain filtered out (dir.len() <= 3).
            assert_eq!(exe_dir(r"C:\app.exe /S"), None);
            // Non-.exe paths keep full slice before comma splitting (e.g. .dll,0).
            assert_eq!(
                exe_dir("C:\\\u{0130}App\\icon.dll,0"),
                Some(PathBuf::from("C:\\\u{0130}App"))
            );
            // Short inputs (< 4 bytes) do not panic.
            assert_eq!(exe_dir("a"), None);
        }
    }

    #[test]
    fn collect_store_apps_parallel_matches_serial_order_and_cancellation() {
        let win = Some(Path::new(r"C:\Windows"));
        let mut records: Vec<StorePackageRecord> = Vec::new();
        for i in 0..32 {
            // Non-removable resource package with plain name before its removable main package.
            records.push(StorePackageRecord {
                full_name: format!(
                    "Contoso.Tool{i:02}_1.0.0.0_neutral_split.scale-100_8wekyb3d8bbwe"
                ),
                display_name: format!("Tool {i:02}"),
                location: Some(PathBuf::from(format!(
                    r"C:\Program Files\WindowsApps\Contoso.Tool{i:02}_res"
                ))),
                is_framework: false,
                is_resource_package: true,
                non_removable: false,
            });
            // Removable main package with indirect name that replaces the resource entry.
            records.push(StorePackageRecord {
                full_name: format!("Contoso.Tool{i:02}_1.0.0.0_x64__8wekyb3d8bbwe"),
                display_name: format!("@{{Contoso.Tool{i:02}?ms-resource://Name}}"),
                location: Some(PathBuf::from(format!(
                    r"C:\Program Files\WindowsApps\Contoso.Tool{i:02}_x64"
                ))),
                is_framework: false,
                is_resource_package: false,
                non_removable: false,
            });
            // Duplicate removable family (must be skipped).
            records.push(StorePackageRecord {
                full_name: format!("contoso.tool{i:02}_1.0.0.0_x86__8wekyb3d8bbwe"),
                display_name: format!("@{{Contoso.Tool{i:02}?ms-resource://Dup}}"),
                location: Some(PathBuf::from(format!(
                    r"C:\Program Files\WindowsApps\Contoso.Tool{i:02}_x86"
                ))),
                is_framework: false,
                is_resource_package: false,
                non_removable: false,
            });
        }

        let resolver = |src: &str| {
            let num = src
                .strip_prefix("@{Contoso.Tool")
                .and_then(|s| s.get(..2))?;
            Some(format!("Tool {num}"))
        };

        // Serial reference implementation.
        let mut serial_out: Vec<InstalledApp> = Vec::new();
        let mut serial_names: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut serial_families: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for pkg in &records {
            let Some((publisher, id_name)) = crate::leftovers::package_names(&pkg.full_name) else {
                continue;
            };
            let removable = is_removable_store_package(
                &StorePackageMeta {
                    full_name: &pkg.full_name,
                    location: pkg.location.as_deref(),
                    is_framework: pkg.is_framework,
                    is_resource_package: pkg.is_resource_package,
                    non_removable: pkg.non_removable,
                },
                win,
            );
            if removable {
                let family = pkg
                    .full_name
                    .split('_')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                if !serial_families.insert(family) {
                    continue;
                }
            }
            let name = if removable {
                resolve_store_display_name(&pkg.display_name, &id_name, resolver)
            } else {
                resolve_store_display_name(&pkg.display_name, &id_name, |_| None)
            };
            push_store_app(
                &mut serial_out,
                &mut serial_names,
                InstalledApp {
                    name,
                    publisher,
                    location: pkg.location.clone(),
                    source: AppSource::Store,
                    entry: None,
                    removable,
                },
            );
        }

        let parallel_out = collect_store_apps(records.clone(), win, resolver);
        assert_eq!(parallel_out, serial_out);

        // Cancelled call returns empty and skips indirect lookups.
        let cancel = AtomicBool::new(true);
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let cancelled = collect_store_apps_cancellable(
            records,
            win,
            |src| {
                calls.fetch_add(1, Ordering::Relaxed);
                resolver(src)
            },
            &cancel,
        );
        assert!(cancelled.is_empty());
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    /// On CI this is the runner's virtual disks; it shows the Windows calls
    /// run, not how a real USB or Thunderbolt drive is classified.
    #[cfg(windows)]
    #[test]
    fn prints_this_pcs_drive_classification() {
        for d in drives() {
            let letter = d.root.to_string_lossy().chars().next().unwrap_or('?');
            let (b, hp) = win::bus_info(letter);
            eprintln!(
                "THIS PC {} bus={b:?} ({}) hotplug={hp:?} -> {:?}, Recycle Bin {} B",
                d.root.display(),
                bus_name(b),
                d.kind,
                d.recycle_bin
            );
            assert_eq!(
                (d.bus, d.hotplug),
                (b, hp),
                "the drive list keeps what Windows said"
            );
        }
    }

    #[test]
    fn hard_link_tracker_deduplicates_internal_and_flags_external_links() {
        let mut t = HardLinkTracker::default();
        // Regular single-link compressed file: 100 KiB logical, 40 KiB allocated.
        t.record_file(100_000, 40_000, Some((1, 10, 1)));
        // File hard-linked twice inside this folder (nlink = 2, seen = 2 -> internal only).
        t.record_file(50_000, 48_000, Some((1, 20, 2)));
        t.record_file(50_000, 48_000, Some((1, 20, 2)));
        // File hard-linked once inside this folder and twice outside (nlink = 3, seen = 1 -> external).
        t.record_file(80_000, 80_000, Some((1, 30, 3)));
        // File hard-linked twice inside and once outside (nlink = 3, seen = 2 -> both internal + external).
        t.record_file(60_000, 60_000, Some((1, 40, 3)));
        t.record_file(60_000, 60_000, Some((1, 40, 3)));

        let sample = t.finish(false);
        assert!(!sample.cancelled);
        assert_eq!(sample.files_measured, 6);
        assert_eq!(sample.logical_bytes, 400_000);
        // Unique allocated: 40k + 48k + 80k + 60k = 228k (two duplicate links avoided: 48k + 60k = 108k).
        assert_eq!(sample.allocated_bytes, 228_000);
        assert_eq!(sample.internal_hard_links, 2);
        assert_eq!(sample.internal_hard_link_bytes, 108_000);
        // Files 30 (80k) and 40 (60k) have nlink > seen.
        assert_eq!(sample.external_hard_link_files, 2);
        assert_eq!(sample.external_hard_link_bytes, 140_000);
    }

    #[test]
    fn hard_link_tracker_merge_combines_disjoint_and_overlapping_links() {
        // Serial baseline with single-link, disjoint hard-linked, cross-worker
        // internal-only hard-linked, and cross-worker internal+external hard-linked files.
        let mut serial = HardLinkTracker::default();
        let records = [
            (100_000, 40_000, Some((1, 10, 1))), // single-link A
            (90_000, 90_000, Some((1, 11, 1))),  // single-link B
            (50_000, 48_000, Some((1, 20, 2))),  // disjoint in A (internal only)
            (50_000, 48_000, Some((1, 20, 2))),
            (70_000, 64_000, Some((1, 30, 3))), // split across A (2) & B (1) -> internal only
            (70_000, 64_000, Some((1, 30, 3))),
            (70_000, 64_000, Some((1, 30, 3))),
            (60_000, 60_000, Some((1, 40, 5))), // split across A (2) & B (2) -> internal + external
            (60_000, 60_000, Some((1, 40, 5))),
            (60_000, 60_000, Some((1, 40, 5))),
            (60_000, 60_000, Some((1, 40, 5))),
            (80_000, 80_000, Some((1, 50, 2))), // disjoint in B (external)
        ];
        for (logical, alloc, link) in records {
            serial.record_file(logical, alloc, link);
        }
        serial.sample.cloud_files_skipped = 5;
        serial.sample.unreadable = 3;
        let expected = serial.finish(false);

        let mut worker_a = HardLinkTracker::default();
        worker_a.record_file(100_000, 40_000, Some((1, 10, 1)));
        worker_a.record_file(50_000, 48_000, Some((1, 20, 2)));
        worker_a.record_file(50_000, 48_000, Some((1, 20, 2)));
        worker_a.record_file(70_000, 64_000, Some((1, 30, 3)));
        worker_a.record_file(70_000, 64_000, Some((1, 30, 3)));
        worker_a.record_file(60_000, 60_000, Some((1, 40, 4))); // lower nlink observed here
        worker_a.record_file(60_000, 60_000, Some((1, 40, 4)));
        worker_a.sample.cloud_files_skipped = 2;
        worker_a.sample.unreadable = 1;

        let mut worker_b = HardLinkTracker::default();
        worker_b.record_file(90_000, 90_000, Some((1, 11, 1)));
        worker_b.record_file(70_000, 64_000, Some((1, 30, 3)));
        worker_b.record_file(60_000, 60_000, Some((1, 40, 5))); // higher nlink observed here
        worker_b.record_file(60_000, 60_000, Some((1, 40, 5)));
        worker_b.record_file(80_000, 80_000, Some((1, 50, 2)));
        worker_b.sample.cloud_files_skipped = 3;
        worker_b.sample.unreadable = 2;

        // Merging into an empty identity tracker first exercises the empty-map fast path.
        let mut merged = HardLinkTracker::default();
        merged.merge(worker_a);
        merged.merge(worker_b);
        let actual = merged.finish(false);

        assert_eq!(actual, expected);
        assert_eq!(actual.files_measured, 12);
        assert_eq!(actual.internal_hard_links, 6);
        assert_eq!(
            actual.internal_hard_link_bytes,
            48_000 + 2 * 64_000 + 3 * 60_000
        );
        assert_eq!(actual.external_hard_link_files, 2); // files 40 and 50
        assert_eq!(actual.external_hard_link_bytes, 60_000 + 80_000);
        assert_eq!(actual.cloud_files_skipped, 5);
        assert_eq!(actual.unreadable, 3);
    }

    #[test]
    fn write_windows_extended_dir_prefix_handles_regular_root_unc_and_prefixed_paths() {
        let mut buf = Vec::new();
        let decode_prefix = |b: &[u16]| String::from_utf16_lossy(b);

        write_windows_extended_dir_prefix(r"C:\Windows\WinSxS".encode_utf16(), &mut buf);
        assert_eq!(decode_prefix(&buf), r"\\?\C:\Windows\WinSxS\");

        // Appending filenames onto the prefix reuses the buffer without reallocating.
        let prefix_len = buf.len();
        buf.extend("file.dll".encode_utf16());
        buf.push(0);
        assert_eq!(
            String::from_utf16_lossy(&buf[..buf.len() - 1]),
            r"\\?\C:\Windows\WinSxS\file.dll"
        );
        buf.truncate(prefix_len);
        buf.extend("other.dll".encode_utf16());
        buf.push(0);
        assert_eq!(
            String::from_utf16_lossy(&buf[..buf.len() - 1]),
            r"\\?\C:\Windows\WinSxS\other.dll"
        );

        // Root path with trailing backslash must not receive a duplicate separator.
        write_windows_extended_dir_prefix(r"C:\".encode_utf16(), &mut buf);
        assert_eq!(decode_prefix(&buf), r"\\?\C:\");

        // Already-prefixed extended paths are preserved.
        write_windows_extended_dir_prefix(r"\\?\C:\already\prefixed".encode_utf16(), &mut buf);
        assert_eq!(decode_prefix(&buf), r"\\?\C:\already\prefixed\");

        write_windows_extended_dir_prefix(r"\\?\C:\".encode_utf16(), &mut buf);
        assert_eq!(decode_prefix(&buf), r"\\?\C:\");

        // UNC paths are preserved without adding \\?\.
        write_windows_extended_dir_prefix(r"\\server\share\dir".encode_utf16(), &mut buf);
        assert_eq!(decode_prefix(&buf), r"\\server\share\dir\");

        write_windows_extended_dir_prefix(r"\\server\share\".encode_utf16(), &mut buf);
        assert_eq!(decode_prefix(&buf), r"\\server\share\");
    }

    /// CompactOS (WOF) files must report their size on disk, not their full
    /// size, however Windows presents their attributes. WinSxS is full of them.
    #[cfg(windows)]
    #[test]
    fn sample_disk_space_reports_compactos_files_at_their_size_on_disk() {
        let dir =
            std::env::temp_dir().join(format!("mopper-disk-space-wof-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("packed.bin");
        let logical = 4u64 << 20;
        std::fs::write(&file, vec![b'w'; logical as usize]).unwrap();

        let out = std::process::Command::new("compact.exe")
            .args(["/c", "/exe:xpress4k"])
            .arg(&file)
            .output()
            .unwrap();
        assert!(out.status.success(), "compact.exe failed: {out:?}");

        let cancel = AtomicBool::new(false);
        let progress = std::sync::atomic::AtomicU64::new(0);
        let sample = sample_disk_space(&dir, &cancel, &progress);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(sample.files_measured, 1);
        assert_eq!(sample.logical_bytes, logical);
        assert!(
            sample.allocated_bytes < logical / 2,
            "a CompactOS file was reported at {} of {logical} bytes",
            sample.allocated_bytes
        );
    }

    #[test]
    fn sample_disk_space_parallel_multi_subdir_deduplicates_across_branches() {
        let dir = std::env::temp_dir().join(format!(
            "mopper-disk-space-parallel-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("root");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let payload = vec![b'p'; 8 * 1024];
        // Create 8 sibling subdirectories (>1 triggers parallel Rayon fold/reduce)
        // with 40 files each (320 regular files total, exercising the 256-file progress flush).
        for d in 0..8 {
            let branch = root.join(format!("branch_{d}"));
            let nested = branch.join("nested");
            std::fs::create_dir_all(&nested).unwrap();
            for f in 0..20 {
                std::fs::write(branch.join(format!("f_{f}.bin")), &payload).unwrap();
                std::fs::write(nested.join(format!("n_{f}.bin")), &payload).unwrap();
            }
        }

        // Cross-branch internal hard link: same file linked across 3 different branches.
        let cross_src = root.join("branch_0").join("cross.bin");
        std::fs::write(&cross_src, &payload).unwrap();
        std::fs::hard_link(&cross_src, root.join("branch_3").join("cross_link1.bin")).unwrap();
        std::fs::hard_link(&cross_src, root.join("branch_7").join("cross_link2.bin")).unwrap();

        // Cross-branch external hard link: 2 links inside root + 1 link outside.
        let ext_src = root.join("branch_1").join("ext.bin");
        std::fs::write(&ext_src, &payload).unwrap();
        std::fs::hard_link(&ext_src, root.join("branch_5").join("ext_in.bin")).unwrap();
        std::fs::hard_link(&ext_src, outside.join("ext_out.bin")).unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("branch_2").join("sym_out")).unwrap();

        let cancel = AtomicBool::new(false);
        let progress = std::sync::atomic::AtomicU64::new(0);
        let sample = sample_disk_space(&root, &cancel, &progress);

        let expected_files = 8 * 40 + 3 + 2;
        assert!(!sample.cancelled);
        assert_eq!(sample.files_measured, expected_files);
        assert_eq!(sample.logical_bytes, expected_files * 8 * 1024);
        // 2 duplicate links from cross.bin + 1 duplicate link from ext.bin = 3 internal hard links.
        assert_eq!(sample.internal_hard_links, 3);
        assert!(sample.internal_hard_link_bytes > 0);
        assert_eq!(sample.external_hard_link_files, 1);
        assert!(sample.external_hard_link_bytes > 0);
        assert_eq!(progress.load(Ordering::Relaxed), expected_files);

        // Pre-cancelled run stops immediately.
        let cancel_now = AtomicBool::new(true);
        let progress_cancel = std::sync::atomic::AtomicU64::new(0);
        let cancelled = sample_disk_space(&root, &cancel_now, &progress_cancel);
        assert!(cancelled.cancelled);
        assert_eq!(cancelled.files_measured, 0);
        assert_eq!(progress_cancel.load(Ordering::Relaxed), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sample_disk_space_deduplicates_real_hard_links_and_respects_cancel() {
        let dir =
            std::env::temp_dir().join(format!("mopper-disk-space-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("inside");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let payload = vec![b'x'; 16 * 1024];
        let a = sub.join("a.bin");
        let b = sub.join("b_hardlink.bin");
        std::fs::write(&a, &payload).unwrap();
        std::fs::hard_link(&a, &b).unwrap();

        let shared_in = sub.join("shared_in.bin");
        let shared_out = outside.join("shared_out.bin");
        std::fs::write(&shared_in, &payload).unwrap();
        std::fs::hard_link(&shared_in, &shared_out).unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, sub.join("link_to_outside")).unwrap();

        let cancel = AtomicBool::new(false);
        let progress = std::sync::atomic::AtomicU64::new(0);
        let sample = sample_disk_space(&sub, &cancel, &progress);

        assert!(!sample.cancelled);
        assert_eq!(sample.files_measured, 3);
        assert_eq!(sample.logical_bytes, 3 * 16 * 1024);
        assert_eq!(sample.internal_hard_links, 1);
        assert_eq!(sample.external_hard_link_files, 1);
        assert!(sample.allocated_bytes > 0);
        assert!(
            sample.allocated_bytes < sample.logical_bytes,
            "deduplicated allocated ({}) should be smaller than logical ({}) when a 16 KiB file is hard-linked twice",
            sample.allocated_bytes,
            sample.logical_bytes
        );
        assert_eq!(progress.load(Ordering::Relaxed), 3);

        // Pre-cancelled run stops immediately with zero files measured.
        let cancel_now = AtomicBool::new(true);
        let progress2 = std::sync::atomic::AtomicU64::new(0);
        let cancelled = sample_disk_space(&sub, &cancel_now, &progress2);
        assert!(cancelled.cancelled);
        assert_eq!(cancelled.files_measured, 0);
        assert_eq!(progress2.load(Ordering::Relaxed), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sample_disk_space_reports_missing_link_and_unreadable_roots() {
        let dir = std::env::temp_dir().join(format!(
            "mopper-disk-space-root-issues-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let real_dir = dir.join("real");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::write(real_dir.join("data.bin"), vec![b'z'; 4096]).unwrap();

        let cancel = AtomicBool::new(false);
        let progress = std::sync::atomic::AtomicU64::new(0);

        // Missing root reports DiskSpaceRootIssue::NotFound.
        let missing = dir.join("does-not-exist");
        let missing_sample = sample_disk_space(&missing, &cancel, &progress);
        assert!(!missing_sample.cancelled);
        assert_eq!(
            missing_sample.root_issue,
            Some(DiskSpaceRootIssue::NotFound)
        );
        assert_eq!(missing_sample.files_measured, 0);

        // Symlink root reports DiskSpaceRootIssue::Link without traversing target.
        #[cfg(unix)]
        {
            let link_path = dir.join("link_root");
            std::os::unix::fs::symlink(&real_dir, &link_path).unwrap();
            let link_sample = sample_disk_space(&link_path, &cancel, &progress);
            assert!(!link_sample.cancelled);
            assert_eq!(link_sample.root_issue, Some(DiskSpaceRootIssue::Link));
            assert_eq!(link_sample.files_measured, 0);
            assert_eq!(link_sample.allocated_bytes, 0);
        }

        // Unreadable directory and unreadable root metadata (skip if running as root).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = dir.join("locked");
            let child = locked.join("nested");
            std::fs::create_dir_all(&child).unwrap();
            std::fs::write(child.join("secret.bin"), b"secret").unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

            // Only assert permission-denied behavior when the current user is
            // actually denied access (e.g. non-root).
            if std::fs::read_dir(&locked).is_err() {
                let locked_sample = sample_disk_space(&locked, &cancel, &progress);
                assert!(!locked_sample.cancelled);
                assert_eq!(locked_sample.files_measured, 0);
                assert!(
                    locked_sample.root_issue == Some(DiskSpaceRootIssue::Unreadable)
                        || locked_sample.unreadable > 0,
                    "expected unreadable directory to record root_issue or unreadable count: {locked_sample:?}"
                );

                let nested_sample = sample_disk_space(&child, &cancel, &progress);
                assert!(!nested_sample.cancelled);
                assert_eq!(
                    nested_sample.root_issue,
                    Some(DiskSpaceRootIssue::Unreadable)
                );
                assert_eq!(nested_sample.files_measured, 0);
            }

            let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hard_link_tracker_merge_swap_preserves_identical_sample() {
        let build_pair = || {
            let mut small = HardLinkTracker::default();
            // Single-link file + 2 hard-linked files (one overlapping with large, one disjoint).
            small.record_file(12_000, 8_192, Some((1, 1, 1)));
            small.record_file(40_000, 32_768, Some((1, 10, 3)));
            small.record_file(40_000, 32_768, Some((1, 10, 3)));
            small.record_file(24_000, 24_576, Some((1, 20, 4)));
            small.sample.cloud_files_skipped = 2;
            small.sample.unreadable = 1;

            let mut large = HardLinkTracker::default();
            // Overlap with small on file 10 (total_nlink=3 -> becomes internal-only)
            // and file 20 (total_nlink=5 > small's 4 -> remains external).
            large.record_file(40_000, 32_768, Some((1, 10, 3)));
            large.record_file(24_000, 24_576, Some((1, 20, 5)));
            large.record_file(24_000, 24_576, Some((1, 20, 5)));
            // Many distinct hard-linked files so large.seen_links.len() >> small.seen_links.len().
            for id in 100..600u64 {
                let nlink = if id % 3 == 0 { 2 } else { 3 };
                large.record_file(16_000, 16_384, Some((1, id, nlink)));
                if id % 2 == 0 {
                    large.record_file(16_000, 16_384, Some((1, id, nlink)));
                }
            }
            large.record_file(9_000, 8_192, Some((1, 2, 1)));
            large.sample.cloud_files_skipped = 7;
            large.sample.unreadable = 4;
            (small, large)
        };

        // Serial reference combining all records in one tracker.
        let mut serial = HardLinkTracker::default();
        serial.record_file(12_000, 8_192, Some((1, 1, 1)));
        serial.record_file(40_000, 32_768, Some((1, 10, 3)));
        serial.record_file(40_000, 32_768, Some((1, 10, 3)));
        serial.record_file(24_000, 24_576, Some((1, 20, 4)));
        serial.record_file(40_000, 32_768, Some((1, 10, 3)));
        serial.record_file(24_000, 24_576, Some((1, 20, 5)));
        serial.record_file(24_000, 24_576, Some((1, 20, 5)));
        for id in 100..600u64 {
            let nlink = if id % 3 == 0 { 2 } else { 3 };
            serial.record_file(16_000, 16_384, Some((1, id, nlink)));
            if id % 2 == 0 {
                serial.record_file(16_000, 16_384, Some((1, id, nlink)));
            }
        }
        serial.record_file(9_000, 8_192, Some((1, 2, 1)));
        serial.sample.cloud_files_skipped = 9;
        serial.sample.unreadable = 5;
        let expected = serial.finish(false);

        // Large child merged into small parent (triggers seen_links swap).
        let (mut small_into_parent, large_child) = build_pair();
        assert!(large_child.seen_links.len() > small_into_parent.seen_links.len());
        small_into_parent.merge(large_child);
        assert_eq!(small_into_parent.finish(false), expected);

        // Small child merged into large parent (no swap).
        let (small_child, mut large_parent) = build_pair();
        assert!(large_parent.seen_links.len() > small_child.seen_links.len());
        large_parent.merge(small_child);
        assert_eq!(large_parent.finish(false), expected);

        // Merging an empty tracker into a populated tracker and vice versa.
        let (_, mut populated) = build_pair();
        let populated_expected = build_pair().1.finish(false);
        populated.merge(HardLinkTracker::default());
        assert_eq!(populated.finish(false), populated_expected);

        let mut empty = HardLinkTracker::default();
        empty.merge(build_pair().1);
        assert_eq!(empty.finish(false), populated_expected);
    }

    #[test]
    fn sample_disk_space_reuses_worker_trackers_across_branching_dirs() {
        let dir = std::env::temp_dir().join(format!(
            "mopper-disk-space-worker-trackers-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("root");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let payload = vec![b'w'; 8 * 1024];
        // Build 4 top-level dirs x 10 subdirs (40+ branching directories) with files.
        for a in 0..4 {
            for b in 0..10 {
                let leaf = root.join(format!("a_{a}")).join(format!("b_{b}"));
                std::fs::create_dir_all(&leaf).unwrap();
                for f in 0..3 {
                    std::fs::write(leaf.join(format!("f_{f}.bin")), &payload).unwrap();
                }
            }
        }
        // Cross-branch internal hard link across 3 distant leaves.
        let cross_src = root.join("a_0").join("b_0").join("cross.bin");
        std::fs::write(&cross_src, &payload).unwrap();
        std::fs::hard_link(
            &cross_src,
            root.join("a_2").join("b_5").join("cross_l1.bin"),
        )
        .unwrap();
        std::fs::hard_link(
            &cross_src,
            root.join("a_3").join("b_9").join("cross_l2.bin"),
        )
        .unwrap();
        // Cross-branch external hard link (2 inside + 1 outside).
        let ext_src = root.join("a_1").join("b_2").join("ext.bin");
        std::fs::write(&ext_src, &payload).unwrap();
        std::fs::hard_link(&ext_src, root.join("a_3").join("b_4").join("ext_in.bin")).unwrap();
        std::fs::hard_link(&ext_src, outside.join("ext_out.bin")).unwrap();

        // 1-thread reference run.
        let single_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let cancel = AtomicBool::new(false);
        let progress_ref = std::sync::atomic::AtomicU64::new(0);
        let expected = single_pool.install(|| sample_disk_space(&root, &cancel, &progress_ref));
        assert_eq!(expected.files_measured, 4 * 10 * 3 + 3 + 2);
        assert_eq!(expected.internal_hard_links, 3);
        assert_eq!(expected.external_hard_link_files, 1);

        // 4-thread pool: tracker creation stays bounded by worker thread count (<= 4),
        // not the 40+ branching directories.
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let progress_pool = std::sync::atomic::AtomicU64::new(0);
        let (created_in_pool, pooled_sample) = pool.install(|| {
            let trackers = WorkerTrackers::new();
            walk_disk_space_dir(&root, &trackers, &cancel, &progress_pool);
            let created = trackers.created_count();
            (created, trackers.into_merged().finish(false))
        });
        assert!(
            (1..=4).contains(&created_in_pool),
            "expected 1..=4 worker trackers for 4-thread pool, got {created_in_pool}"
        );
        assert_eq!(pooled_sample, expected);
        assert_eq!(
            progress_pool.load(Ordering::Relaxed),
            expected.files_measured
        );

        // Direct call outside a Rayon pool (exercises fallback slot for root).
        let progress_direct = std::sync::atomic::AtomicU64::new(0);
        let direct_sample = sample_disk_space(&root, &cancel, &progress_direct);
        assert_eq!(direct_sample, expected);
        assert_eq!(
            progress_direct.load(Ordering::Relaxed),
            expected.files_measured
        );

        // Immediate cancellation creates zero worker trackers.
        let cancel_now = AtomicBool::new(true);
        let progress_cancel = std::sync::atomic::AtomicU64::new(0);
        let (created_cancelled, cancelled_sample) = pool.install(|| {
            let trackers = WorkerTrackers::new();
            walk_disk_space_dir(&root, &trackers, &cancel_now, &progress_cancel);
            let created = trackers.created_count();
            (created, trackers.into_merged().finish(true))
        });
        assert_eq!(created_cancelled, 0);
        assert!(cancelled_sample.cancelled);
        assert_eq!(cancelled_sample.files_measured, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
