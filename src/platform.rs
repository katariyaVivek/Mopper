//! Operating-system calls. Everything Windows-specific lives here (plus the
//! directory enumeration in `walk.rs`). Non-Windows fallbacks exist only so the
//! code builds, tests and runs on a Linux development machine.

use crate::model::{Drive, DriveKind};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct InstalledApp {
    pub name: String,
    pub publisher: String,
    pub location: Option<PathBuf>,
    pub source: AppSource,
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

/// Well-known folders, read from the environment Windows sets for every process.
#[derive(Clone, Debug, Default)]
pub struct KnownDirs {
    pub local_appdata: Option<PathBuf>,
    pub appdata: Option<PathBuf>,
    pub programdata: Option<PathBuf>,
    pub program_files: Option<PathBuf>,
    pub program_files_x86: Option<PathBuf>,
    pub windir: Option<PathBuf>,
    pub temp: Option<PathBuf>,
    pub userprofile: Option<PathBuf>,
}

impl KnownDirs {
    pub fn from_env() -> Self {
        let get = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        KnownDirs {
            local_appdata: get("LOCALAPPDATA"),
            appdata: get("APPDATA"),
            programdata: get("ProgramData").or_else(|| get("PROGRAMDATA")),
            program_files: get("ProgramFiles").or_else(|| get("PROGRAMFILES")),
            program_files_x86: get("ProgramFiles(x86)").or_else(|| get("PROGRAMFILES(X86)")),
            windir: get("SystemRoot").or_else(|| get("windir")),
            temp: get("TEMP").or_else(|| get("TMP")),
            userprofile: get("USERPROFILE"),
        }
    }

    /// Expand a `%NAME%` prefix used in the rule catalog.
    pub fn expand(&self, var: &str) -> Option<&Path> {
        let p = match var {
            "LOCALAPPDATA" => &self.local_appdata,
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

/// True if `child` is `parent` or inside it (case-insensitive).
pub fn is_within(child: &Path, parent: &Path) -> bool {
    let c = norm(child);
    let p = norm(parent);
    c == p || (c.starts_with(&p) && (p.ends_with('\\') || c[p.len()..].starts_with('\\')))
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

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    /// Some(true) for an external bus (USB, SD, MMC, FireWire), Some(false)
    /// for any other bus, None when Windows wouldn't say.
    fn external_bus(letter: char) -> Option<bool> {
        unsafe {
            let dev = wide(&format!("\\\\.\\{letter}:"));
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
                return None;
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
            CloseHandle(h);
            if ok == 0 || (ret as usize) < std::mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
                return None;
            }
            let d = &*(buf.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR);
            Some(d.BusType == BusTypeUsb || d.BusType == BusTypeSd || d.BusType == BusTypeMmc || d.BusType == BusType1394)
        }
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
        let w = wide(&root.to_string_lossy());
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) };
        (ok != 0).then_some(free)
    }

    fn is_system_drive(letter: char) -> bool {
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        sys.chars().next().is_some_and(|c| c.eq_ignore_ascii_case(&letter))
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
            let kind = match ty {
                // External USB disks report as fixed; check the bus too. If
                // Windows won't say, only the system drive counts as internal:
                // any other drive waits for the user to opt in (decision 7).
                FIXED => match external_bus(letter) {
                    Some(false) => DriveKind::Internal,
                    None if is_system_drive(letter) => DriveKind::Internal,
                    _ => DriveKind::Removable,
                },
                REMOVABLE => DriveKind::Removable,
                REMOTE => DriveKind::Network,
                _ => DriveKind::Other,
            };
            if kind == DriveKind::Other {
                continue; // CD drives, RAM disks…
            }
            let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
            let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) };
            if ok == 0 {
                continue; // empty card reader etc.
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
            let recycle_bin = if kind == DriveKind::Network { 0 } else { recycle_bin_bytes(&root) };
            out.push(Drive { root: PathBuf::from(root), label, kind, total, free, recycle_bin });
        }
        // C: (the system drive) first, as decided in question 7.
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_uppercase();
        out.sort_by_key(|d| !d.root.to_string_lossy().to_uppercase().starts_with(&sys));
        out
    }

    pub fn installed_apps() -> Vec<InstalledApp> {
        use winreg::enums::*;
        use winreg::RegKey;
        let roots = [
            (HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
            (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
            (HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        ];
        let mut out = Vec::new();
        for (hive, path) in roots {
            let Ok(key) = RegKey::predef(hive).open_subkey_with_flags(path, KEY_READ) else {
                continue;
            };
            for sub in key.enum_keys().flatten() {
                let Ok(k) = key.open_subkey_with_flags(&sub, KEY_READ) else { continue };
                let name: String = k.get_value("DisplayName").unwrap_or_default();
                if name.trim().is_empty() {
                    continue;
                }
                let publisher: String = k.get_value("Publisher").unwrap_or_default();
                let loc: String = k.get_value("InstallLocation").unwrap_or_default();
                let mut location = clean_path(&loc);
                if location.is_none() {
                    // Fall back to the folder holding the uninstaller or the icon.
                    for v in ["UninstallString", "DisplayIcon"] {
                        let s: String = k.get_value(v).unwrap_or_default();
                        if let Some(p) = exe_dir(&s) {
                            location = Some(p);
                            break;
                        }
                    }
                }
                out.push(InstalledApp { name: name.trim().to_string(), publisher, location, source: AppSource::Programs });
            }
        }
        out.extend(store_apps());
        out
    }

    /// Microsoft Store / MSIX packages registered for this user. They are not
    /// in the Uninstall keys, so without this their folders look abandoned.
    fn store_apps() -> Vec<InstalledApp> {
        use winreg::enums::*;
        use winreg::RegKey;
        const PACKAGES: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
        let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(PACKAGES, KEY_READ) else {
            return vec![];
        };
        let mut out: Vec<InstalledApp> = Vec::new();
        for full in key.enum_keys().flatten() {
            let Some((publisher, id_name)) = crate::leftovers::package_names(&full) else { continue };
            let k = key.open_subkey_with_flags(&full, KEY_READ).ok();
            let display: String = k.as_ref().and_then(|k| k.get_value("DisplayName").ok()).unwrap_or_default();
            let name = if display.trim().is_empty() || display.starts_with('@') { id_name } else { display.trim().to_string() };
            let root: String = k.as_ref().and_then(|k| k.get_value("PackageRootFolder").ok()).unwrap_or_default();
            if out.iter().any(|a| a.name == name) {
                continue; // one entry per app, not per version or architecture
            }
            out.push(InstalledApp { name, publisher, location: clean_path(&root), source: AppSource::Store });
        }
        out
    }

    fn clean_path(s: &str) -> Option<PathBuf> {
        let t = s.trim().trim_matches('"').trim();
        (t.len() > 3).then(|| PathBuf::from(t))
    }

    /// The directory of the executable in a command line like
    /// `"C:\Program Files\Foo\uninst.exe" /S` or `C:\Foo\app.exe,0`.
    fn exe_dir(cmd: &str) -> Option<PathBuf> {
        let cmd = cmd.trim();
        let exe = if let Some(rest) = cmd.strip_prefix('"') {
            rest.split('"').next()?
        } else {
            let lower = cmd.to_lowercase();
            let end = lower.find(".exe").map(|i| i + 4).unwrap_or(cmd.len());
            &cmd[..end]
        };
        let exe = exe.split(',').next()?;
        let p = PathBuf::from(exe);
        let lower = exe.to_lowercase();
        // msiexec / rundll32 live in System32 and say nothing about the app.
        if lower.contains("\\windows\\") || !lower.contains(":\\") {
            return None;
        }
        p.parent().map(Path::to_path_buf).filter(|d| d.as_os_str().len() > 3)
    }

    /// Windows background mode lowers CPU, I/O and memory priority of the
    /// calling thread. Low memory priority is put back when leaving it.
    pub fn set_background(on: bool) {
        use windows_sys::Win32::System::Threading::*;
        unsafe {
            let mode = if on { THREAD_MODE_BACKGROUND_BEGIN } else { THREAD_MODE_BACKGROUND_END };
            SetThreadPriority(GetCurrentThread(), mode as i32);
        }
        if !on {
            low_memory_priority();
        }
    }

    /// Pages this thread reads are the first to be dropped when memory is
    /// short, so the scan doesn't push other apps out of RAM.
    pub fn low_memory_priority() {
        use windows_sys::Win32::System::Threading::*;
        unsafe {
            let info = MEMORY_PRIORITY_INFORMATION { MemoryPriority: MEMORY_PRIORITY_LOW };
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
            let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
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
        query: isize,
        counter: isize,
        buf: Vec<u8>,
    }

    // The PDH handles are only used from the pace thread that created them.
    unsafe impl Send for OtherWrites {}

    const SKIP: &[&str] = &["_total", "idle", "system", "secure system", "registry", "memory compression"];

    impl OtherWrites {
        pub fn open() -> Option<Self> {
            use windows_sys::Win32::System::Performance::*;
            let path: Vec<u16> = "\\Process(*)\\IO Write Bytes/sec\0".encode_utf16().collect();
            unsafe {
                let mut query: isize = 0;
                if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                    return None;
                }
                let mut counter: isize = 0;
                if PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) != 0 {
                    PdhCloseQuery(query);
                    return None;
                }
                PdhCollectQueryData(query);
                Some(OtherWrites { query, counter, buf: Vec::new() })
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
                let r = PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, std::ptr::null_mut());
                if r != PDH_MORE_DATA || size == 0 {
                    return None;
                }
                // u64-aligned buffer, reused between calls.
                self.buf.resize(size as usize + 8, 0);
                let items = self.buf.as_mut_ptr().add(self.buf.as_ptr().align_offset(8)) as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
                if PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, items) != 0 {
                    return None;
                }
                let mut total = 0.0;
                for i in 0..count as usize {
                    let it = &*items.add(i);
                    let mut n = 0;
                    while *it.szName.add(n) != 0 {
                        n += 1;
                    }
                    let name = String::from_utf16_lossy(std::slice::from_raw_parts(it.szName, n)).to_lowercase();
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

    pub fn show_in_explorer(path: &Path) {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn();
    }
}

#[cfg(windows)]
pub use win::{drives, free_space, input_idle_ms, installed_apps, low_memory_priority, memory_used, set_background, show_in_explorer, OtherWrites};

// ------------------------------------------------------------ elsewhere --

#[cfg(not(windows))]
pub fn drives() -> Vec<Drive> {
    let root = std::env::var_os("MOPPER_SCAN_ROOT").map(PathBuf::from).unwrap_or_else(|| "/".into());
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
    if let Some(t) = std::env::var("MOPPER_DEMO_TOTAL").ok().and_then(|v| v.parse().ok()) {
        total = t;
        free = std::env::var("MOPPER_DEMO_FREE").ok().and_then(|v| v.parse().ok()).unwrap_or(free);
    }
    vec![Drive { root, label: "Local Disk".into(), kind: DriveKind::Internal, total, free, recycle_bin: 0 }]
}

#[cfg(not(windows))]
pub fn free_space(root: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(root.to_string_lossy().as_bytes()).ok()?;
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut s) == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
    }
}

/// Dev/test stand-in: `MOPPER_FAKE_APPS="Name|Publisher|Location;…"`.
#[cfg(not(windows))]
pub fn installed_apps() -> Vec<InstalledApp> {
    std::env::var("MOPPER_FAKE_APPS")
        .unwrap_or_default()
        .split(';')
        .filter(|s| !s.is_empty())
        .map(|s| {
            let mut it = s.split('|');
            InstalledApp {
                name: it.next().unwrap_or("").into(),
                publisher: it.next().unwrap_or("").into(),
                location: it.next().filter(|l| !l.is_empty()).map(PathBuf::from),
                source: AppSource::Programs,
            }
        })
        .collect()
}

#[cfg(not(windows))]
pub fn set_background(_on: bool) {}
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
pub fn show_in_explorer(path: &Path) {
    let _ = std::process::Command::new("xdg-open").arg(path.parent().unwrap_or(path)).spawn();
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
}

impl WinTool {
    pub fn label(self) -> &'static str {
        match self {
            WinTool::StorageSettings => "Open Storage settings",
            WinTool::RecycleBin => "Open Recycle Bin",
            WinTool::SystemProtection => "Open System Protection",
            WinTool::PerformanceOptions => "Open Performance Options",
        }
    }
}

pub fn open_tool(tool: WinTool) {
    let (program, arg) = match tool {
        WinTool::StorageSettings => ("explorer.exe", Some("ms-settings:storagesense")),
        WinTool::RecycleBin => ("explorer.exe", Some("shell:RecycleBinFolder")),
        WinTool::SystemProtection => ("SystemPropertiesProtection.exe", None),
        WinTool::PerformanceOptions => ("SystemPropertiesPerformance.exe", None),
    };
    if cfg!(windows) {
        let mut c = std::process::Command::new(program);
        if let Some(a) = arg {
            c.arg(a);
        }
        let _ = c.spawn();
    } else {
        eprintln!("Would open {program} {}", arg.unwrap_or(""));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn within() {
        assert!(is_within(Path::new(r"C:\Users\A\AppData"), Path::new(r"c:\users")));
        assert!(!is_within(Path::new(r"C:\Users2"), Path::new(r"C:\Users")));
        assert!(is_within(Path::new(r"C:\Windows"), Path::new(r"C:\")));
        assert!(is_within(Path::new(r"C:\Users"), Path::new(r"C:\Users\")));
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
