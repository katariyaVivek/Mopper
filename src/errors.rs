//! Shared user-facing error boundary and OS/COM error classification.
//!
//! Mopper shows consequence-first plain English everywhere in the UI (decision 8).
//! Raw `std::io::Error` messages, Win32 error strings, pipe errors, and COM
//! `HRESULT` hex codes are translated through this module into a [`UserError`]
//! whose default display (`summary` + optional `next_step`) never leaks internal
//! OS jargon. When a raw diagnostic string exists, it is kept in `technical` so
//! the UI can offer a collapsed *Technical details* toggle with a Copy action.

use std::fmt;
use std::io::{self, ErrorKind};

/// A user-facing error with plain-English copy and optional collapsed diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserError {
    /// Plain-English consequence / summary shown by default.
    pub summary: String,
    /// Optional plain-English next step shown right after `summary`.
    pub next_step: Option<String>,
    /// Optional raw OS, pipe, or COM diagnostic string kept hidden by default.
    pub technical: Option<String>,
}

impl UserError {
    /// Creates a plain-English error with no separate next step or raw detail.
    pub fn plain(summary: impl Into<String>) -> Self {
        Self {
            summary: summary.into(),
            next_step: None,
            technical: None,
        }
    }

    /// Creates a plain-English error with a summary and an actionable next step.
    pub fn with_next_step(summary: impl Into<String>, next_step: impl Into<String>) -> Self {
        let next = next_step.into();
        Self {
            summary: summary.into(),
            next_step: if next.is_empty() { None } else { Some(next) },
            technical: None,
        }
    }

    /// Attaches a raw technical diagnostic string (hidden unless expanded).
    pub fn with_technical(mut self, technical: impl Into<String>) -> Self {
        let raw = technical.into();
        let trimmed = raw.trim();
        self.technical = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        self
    }

    /// The default plain-English text (`summary` + optional `next_step`).
    /// Never includes `technical`.
    pub fn message(&self) -> String {
        match &self.next_step {
            Some(next) if !next.is_empty() => format!("{} {next}", self.summary),
            _ => self.summary.clone(),
        }
    }

    /// The raw technical diagnostic string, if present and non-empty.
    pub fn technical(&self) -> Option<&str> {
        self.technical.as_deref().filter(|s| !s.is_empty())
    }

    /// Convenience helper for checking whether the default plain-English
    /// message contains `pat`.
    #[cfg(test)]
    pub fn contains(&self, pat: &str) -> bool {
        self.message().contains(pat)
    }
}

impl fmt::Display for UserError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl From<&str> for UserError {
    fn from(s: &str) -> Self {
        Self::plain(s)
    }
}

impl From<String> for UserError {
    fn from(s: String) -> Self {
        Self::plain(s)
    }
}

#[cfg(test)]
impl PartialEq<String> for UserError {
    fn eq(&self, other: &String) -> bool {
        self.message() == *other
    }
}

#[cfg(test)]
impl PartialEq<&str> for UserError {
    fn eq(&self, other: &&str) -> bool {
        self.message() == *other
    }
}

/// Where an OS or COM error happened, so the classifier writes consequence-first
/// copy that fits the user's current action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IoContext {
    /// Reading a drive's root folder during a scan.
    DriveRead,
    /// Deleting or recycling one file or folder during cleanup.
    CleanItem { name: String },
    /// Opening or holding a folder before cleaning it.
    OpenFolder { target: String },
    /// Listing entries inside a folder during cleanup.
    ListFolder { target: String },
    /// Reading metadata/details for a file during cleanup.
    ReadFileDetails { name: String },
    /// Listing running programs to check whether an app is open.
    ListRunningApps,
    /// Starting Windows' Recycle Bin (`IFileOperation` / COM).
    StartRecycleBin,
    /// Starting the background cleaner thread.
    StartCleanThread,
    /// Starting the background administrator-retry thread.
    StartRetryThread,
    /// Starting the background uninstaller thread.
    StartUninstallThread { app: String },
    /// Starting the background leftover-lookup thread after an uninstall.
    StartLeftoverLookupThread { app: String },
    /// Reading an app's uninstall entry from the Windows registry.
    #[cfg(any(windows, test))]
    ReadUninstallEntry,
    /// Starting an app's uninstaller (`ShellExecuteExW`).
    #[cfg(any(windows, test))]
    StartUninstaller,
    /// Starting the background disk-space check thread.
    StartDiskSpaceThread,
    /// Checking or opening a folder to inspect it.
    InspectFolder,
    /// Starting the background folder-inspection thread.
    StartInspectThread,
    /// Starting the background largest-files scan thread.
    StartLargestFilesThread,
    /// Starting the background duplicate-files scan thread.
    StartDuplicatesThread,
    /// Starting the background file-preview thread.
    StartPreviewThread,
    /// Starting the elevated measuring helper (`ShellExecuteExW` / process spawn).
    #[cfg(any(windows, test))]
    ElevatedStart,
    /// Named-pipe or helper IPC failure during administrator retry.
    #[cfg(any(windows, test))]
    ElevatedPipe,
    /// Resolving or launching File Explorer or a Windows Settings tool.
    LaunchTool { tool: String },
    /// Reading the opt-in history file or checking its folder.
    HistoryRead,
    /// Writing or replacing the opt-in history file.
    HistorySave,
    /// Deleting the opt-in history file during *Forget history*.
    HistoryDelete,
}

/// Known shell copy-engine `HRESULT` values that map cleanly to Win32 meanings
/// (values from `sherrors.h`; checked against the `windows` crate at compile
/// time on Windows below).
#[cfg(any(windows, test))]
const COPYENGINE_E_REQUIRES_ELEVATION_U32: u32 = 0x8027_0002;
#[cfg(any(windows, test))]
const COPYENGINE_E_ACCESS_DENIED_SRC_U32: u32 = 0x8027_0021;
#[cfg(any(windows, test))]
const COPYENGINE_E_SHARING_VIOLATION_SRC_U32: u32 = 0x8027_0027;
#[cfg(any(windows, test))]
const COPYENGINE_E_SHARING_VIOLATION_DEST_U32: u32 = 0x8027_0028;

#[cfg(windows)]
const _: () = {
    use windows::Win32::UI::Shell as sh;
    assert!(sh::COPYENGINE_E_REQUIRES_ELEVATION.0 as u32 == COPYENGINE_E_REQUIRES_ELEVATION_U32);
    assert!(sh::COPYENGINE_E_ACCESS_DENIED_SRC.0 as u32 == COPYENGINE_E_ACCESS_DENIED_SRC_U32);
    assert!(
        sh::COPYENGINE_E_SHARING_VIOLATION_SRC.0 as u32 == COPYENGINE_E_SHARING_VIOLATION_SRC_U32
    );
    assert!(
        sh::COPYENGINE_E_SHARING_VIOLATION_DEST.0 as u32 == COPYENGINE_E_SHARING_VIOLATION_DEST_U32
    );
};

/// Translates a COM `HRESULT` into a `std::io::Error` so Win32 and shell
/// copy-engine codes keep their Win32 numbers (preserving `in_use` and `denied`
/// classification in `clean.rs`) while unclassified COM codes carry their hex
/// only inside the error payload (which [`classify_io_error`] routes to
/// `UserError::technical`, never default UI text).
#[cfg(any(windows, test))]
pub fn io_error_from_hresult(hr: u32, os_message: &str) -> io::Error {
    if hr >> 16 == 0x8007 {
        io::Error::from_raw_os_error((hr & 0xFFFF) as i32)
    } else if hr == COPYENGINE_E_SHARING_VIOLATION_SRC_U32
        || hr == COPYENGINE_E_SHARING_VIOLATION_DEST_U32
    {
        io::Error::from_raw_os_error(32) // ERROR_SHARING_VIOLATION
    } else if hr == COPYENGINE_E_ACCESS_DENIED_SRC_U32 || hr == COPYENGINE_E_REQUIRES_ELEVATION_U32
    {
        io::Error::from_raw_os_error(5) // ERROR_ACCESS_DENIED
    } else {
        let trimmed = os_message.trim();
        let detail = if trimmed.is_empty() {
            format!("HRESULT 0x{hr:08X}")
        } else {
            format!("{trimmed} (0x{hr:08X})")
        };
        io::Error::other(detail)
    }
}

/// Classifies a COM `HRESULT` directly into a plain-English [`UserError`].
/// Hex codes and raw OS messages are placed only in `technical`.
#[cfg(test)]
pub fn classify_hresult_code(hr: u32, os_message: &str, ctx: IoContext) -> UserError {
    let io_err = io_error_from_hresult(hr, os_message);
    let mut classified = classify_io_error(&io_err, ctx);
    let trimmed = os_message.trim();
    let tech = if trimmed.is_empty() {
        format!("HRESULT 0x{hr:08X}")
    } else {
        format!("{trimmed} (0x{hr:08X})")
    };
    classified.technical = Some(tech);
    classified
}

/// Classifies a `std::io::Error` into a consequence-first plain-English
/// [`UserError`] with the raw OS error stored only in `technical`.
pub fn classify_io_error(err: &io::Error, ctx: IoContext) -> UserError {
    let raw = err.to_string();
    classify_parts(err.kind(), err.raw_os_error(), raw, ctx)
}

/// Classifies a failure string (such as binary resolution) when no `io::Error`
/// is available, keeping the raw detail strictly in `technical`.
pub fn classify_message(raw_detail: impl Into<String>, ctx: IoContext) -> UserError {
    classify_parts(ErrorKind::Other, None, raw_detail.into(), ctx)
}

fn classify_parts(
    kind: ErrorKind,
    raw_os: Option<i32>,
    raw_detail: String,
    ctx: IoContext,
) -> UserError {
    let base = match ctx {
        IoContext::DriveRead => classify_drive_read(kind, raw_os),
        IoContext::CleanItem { name } => classify_clean_item(&name, kind, raw_os),
        IoContext::OpenFolder { target } => classify_open_folder(&target, kind, raw_os),
        IoContext::ListFolder { target } => classify_list_folder(&target, kind, raw_os),
        IoContext::ReadFileDetails { name } => classify_read_file_details(&name, kind, raw_os),
        IoContext::ListRunningApps => classify_list_running_apps(kind, raw_os),
        IoContext::StartRecycleBin => classify_start_recycle_bin(kind, raw_os),
        IoContext::StartCleanThread => UserError::with_next_step(
            "Mopper couldn't start cleaning. Nothing was cleaned.",
            "Close other busy apps and try again.",
        ),
        IoContext::StartRetryThread => UserError::with_next_step(
            "Mopper couldn't start measuring as administrator.",
            "Sizes marked ≥ are still at least that.",
        ),
        IoContext::StartUninstallThread { app } => UserError::with_next_step(
            format!("Mopper couldn't start the uninstaller for {app}. Nothing changed."),
            "Try again, or open Installed apps in Windows Settings.",
        ),
        IoContext::StartLeftoverLookupThread { app } => UserError::with_next_step(
            format!("Windows no longer lists {app}. Mopper couldn't look for what it left."),
            "Scan again looks again.",
        ),
        #[cfg(any(windows, test))]
        IoContext::ReadUninstallEntry => classify_read_uninstall_entry(kind, raw_os),
        #[cfg(any(windows, test))]
        IoContext::StartUninstaller => classify_start_uninstaller(kind, raw_os),
        IoContext::StartDiskSpaceThread => UserError::with_next_step(
            "Mopper couldn't start checking space on disk.",
            "Close other busy apps and try again.",
        ),
        IoContext::InspectFolder => classify_inspect_folder(kind, raw_os),
        IoContext::StartInspectThread => UserError::with_next_step(
            "Mopper couldn't start measuring that folder.",
            "Close other busy apps and try again.",
        ),
        IoContext::StartLargestFilesThread => UserError::with_next_step(
            "Mopper couldn't start scanning this drive for largest files.",
            "Close other busy apps and try again.",
        ),
        IoContext::StartDuplicatesThread => UserError::with_next_step(
            "Mopper couldn't start scanning this drive for duplicate files.",
            "Close other busy apps and try again.",
        ),
        IoContext::StartPreviewThread => UserError::with_next_step(
            "Mopper couldn't start the file preview.",
            "Close other busy apps and try again.",
        ),
        #[cfg(any(windows, test))]
        IoContext::ElevatedStart => classify_elevated_start(kind, raw_os),
        #[cfg(any(windows, test))]
        IoContext::ElevatedPipe => classify_elevated_pipe(kind, raw_os),
        IoContext::LaunchTool { tool } => classify_launch_tool(&tool, kind, raw_os),
        IoContext::HistoryRead => classify_history_read(kind, raw_os),
        IoContext::HistorySave => classify_history_save(kind, raw_os),
        IoContext::HistoryDelete => classify_history_delete(kind, raw_os),
    };
    base.with_technical(raw_detail)
}

fn classify_drive_read(kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    #[cfg(windows)]
    if let Some(code) = raw_os {
        // ERROR_NOT_READY (21), ERROR_BAD_NETPATH (53), ERROR_DEV_NOT_EXIST (55).
        if matches!(code, 21 | 53 | 55) {
            return UserError::plain("The drive isn't ready or was disconnected.");
        }
    }
    #[cfg(not(windows))]
    let _ = raw_os;
    match kind {
        ErrorKind::NotFound => {
            UserError::plain("The drive isn't connected or its root folder couldn't be found.")
        }
        ErrorKind::PermissionDenied => {
            UserError::plain("Windows didn't let Mopper read this drive (access denied).")
        }
        ErrorKind::NotConnected
        | ErrorKind::NetworkUnreachable
        | ErrorKind::HostUnreachable
        | ErrorKind::ConnectionRefused
        | ErrorKind::ConnectionReset
        | ErrorKind::TimedOut => UserError::plain("Couldn't reach this drive over the network."),
        _ => UserError::with_next_step(
            "Mopper couldn't read this drive.",
            "Check that it's connected and ready, then try scanning again.",
        ),
    }
}

fn classify_inspect_folder(kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    #[cfg(windows)]
    if let Some(code) = raw_os {
        if code == 5 {
            return UserError::with_next_step(
                "Windows didn't let Mopper open that folder (access denied).",
                "Check your permissions or open it in File Explorer, then try again.",
            );
        }
        // ERROR_NOT_READY (21), ERROR_BAD_NETPATH (53), ERROR_DEV_NOT_EXIST (55).
        if matches!(code, 21 | 53 | 55) {
            return UserError::with_next_step(
                "Mopper couldn't open that folder because its drive isn't ready or was disconnected.",
                "Reconnect the drive and try again.",
            );
        }
        if matches!(code, 2 | 3) {
            return UserError::with_next_step(
                "That folder wasn't found.",
                "It may have been moved or deleted. Check the path and try again.",
            );
        }
    }
    #[cfg(not(windows))]
    let _ = raw_os;
    match kind {
        ErrorKind::PermissionDenied => UserError::with_next_step(
            "Windows didn't let Mopper open that folder (access denied).",
            "Check your permissions or open it in File Explorer, then try again.",
        ),
        ErrorKind::NotFound => UserError::with_next_step(
            "That folder wasn't found.",
            "It may have been moved or deleted. Check the path and try again.",
        ),
        ErrorKind::NotConnected
        | ErrorKind::NetworkUnreachable
        | ErrorKind::HostUnreachable
        | ErrorKind::ConnectionRefused
        | ErrorKind::ConnectionReset
        | ErrorKind::TimedOut => UserError::with_next_step(
            "Mopper couldn't open that folder because its drive isn't reachable.",
            "Check the drive or network connection and try again.",
        ),
        _ => UserError::with_next_step(
            "Mopper couldn't open that folder.",
            "Check that it's still available and try again.",
        ),
    }
}

fn classify_clean_item(name: &str, kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    #[cfg(windows)]
    if let Some(code) = raw_os {
        if matches!(code, 32 | 33) {
            return UserError::with_next_step(
                format!("{name} was left because another program is using it."),
                "Close the app or restart Windows, then scan and clean again.",
            );
        }
        if code == 5 {
            return UserError::plain(format!(
                "{name} was left because Windows refused access to it."
            ));
        }
        if matches!(code, 21 | 53 | 55) {
            return UserError::with_next_step(
                format!("{name} was left because the drive became unavailable."),
                "Reconnect the drive and scan again.",
            );
        }
    }
    #[cfg(not(windows))]
    let _ = raw_os;
    match kind {
        ErrorKind::PermissionDenied => UserError::plain(format!(
            "{name} was left because Windows refused access to it."
        )),
        ErrorKind::NotFound => UserError::plain(format!(
            "{name} was left because it was no longer there when Mopper checked."
        )),
        _ => UserError::with_next_step(
            format!("{name} was left because Windows returned an unexpected error."),
            "Scan again to check whether it can be cleaned later.",
        ),
    }
}

fn classify_open_folder(target: &str, kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    #[cfg(windows)]
    let is_denied = raw_os == Some(5) || kind == ErrorKind::PermissionDenied;
    #[cfg(not(windows))]
    let is_denied = {
        let _ = raw_os;
        kind == ErrorKind::PermissionDenied
    };
    if is_denied {
        UserError::plain(format!(
            "Windows didn't let Mopper open {target} (access denied), so nothing there was cleaned."
        ))
    } else {
        UserError::with_next_step(
            format!("Windows didn't let Mopper open {target}, so nothing there was cleaned."),
            "Scan again and try once the folder is available.",
        )
    }
}

fn classify_list_folder(target: &str, kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    #[cfg(windows)]
    let is_denied = raw_os == Some(5) || kind == ErrorKind::PermissionDenied;
    #[cfg(not(windows))]
    let is_denied = {
        let _ = raw_os;
        kind == ErrorKind::PermissionDenied
    };
    if is_denied {
        UserError::plain(format!(
            "Windows didn't let Mopper read all of {target} (access denied), so some files there weren't checked."
        ))
    } else {
        UserError::plain(format!(
            "Windows stopped listing {target} partway, so some files there weren't checked."
        ))
    }
}

fn classify_read_file_details(name: &str, kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    #[cfg(windows)]
    let is_denied = raw_os == Some(5) || kind == ErrorKind::PermissionDenied;
    #[cfg(not(windows))]
    let is_denied = {
        let _ = raw_os;
        kind == ErrorKind::PermissionDenied
    };
    if is_denied {
        UserError::plain(format!(
            "{name} was left: Windows didn't let Mopper read its details."
        ))
    } else {
        UserError::plain(format!(
            "{name} was left: Mopper couldn't read its details."
        ))
    }
}

fn classify_list_running_apps(kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    let _ = (kind, raw_os);
    UserError::with_next_step(
        "Windows didn't let Mopper see which programs are running, so it can't tell whether one of them still uses these files. Nothing was cleaned.",
        "Try again in a moment.",
    )
}

fn classify_start_recycle_bin(kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    let _ = (kind, raw_os);
    UserError::with_next_step(
        "Windows' Recycle Bin couldn't be started, so Mopper left these files rather than delete them for good.",
        "Try again, or open the Recycle Bin in Windows to check its status.",
    )
}

#[cfg(any(windows, test))]
fn classify_read_uninstall_entry(kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    #[cfg(windows)]
    let is_denied = raw_os == Some(5) || kind == ErrorKind::PermissionDenied;
    #[cfg(not(windows))]
    let is_denied = {
        let _ = raw_os;
        kind == ErrorKind::PermissionDenied
    };
    if is_denied {
        UserError::plain("Windows didn't let Mopper read its uninstall entry (access denied).")
    } else {
        UserError::plain("Windows didn't let Mopper read its uninstall entry.")
    }
}

#[cfg(any(windows, test))]
fn classify_start_uninstaller(kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    #[cfg(windows)]
    let is_not_found = matches!(raw_os, Some(2 | 3)) || kind == ErrorKind::NotFound;
    #[cfg(not(windows))]
    let is_not_found = kind == ErrorKind::NotFound;

    #[cfg(windows)]
    let is_denied = raw_os == Some(5) || kind == ErrorKind::PermissionDenied;
    #[cfg(not(windows))]
    let is_denied = {
        let _ = raw_os;
        kind == ErrorKind::PermissionDenied
    };

    if is_not_found {
        UserError::plain("The uninstaller Windows lists isn't there any more.")
    } else if is_denied {
        UserError::plain("Windows didn't allow starting its uninstaller (access denied).")
    } else {
        UserError::plain("Windows couldn't start its uninstaller.")
    }
}

#[cfg(any(windows, test))]
fn classify_elevated_start(kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    #[cfg(windows)]
    if raw_os == Some(5) || kind == ErrorKind::PermissionDenied {
        return UserError::with_next_step(
            "Windows didn't allow starting the administrator helper.",
            "Sizes marked ≥ are still at least that.",
        );
    }
    #[cfg(not(windows))]
    let _ = (kind, raw_os);
    UserError::with_next_step(
        "Windows couldn't start the administrator helper.",
        "Sizes marked ≥ are still at least that.",
    )
}

#[cfg(any(windows, test))]
fn classify_elevated_pipe(kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    let _ = raw_os;
    match kind {
        ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof => UserError::with_next_step(
            "The administrator helper stopped before it finished measuring.",
            "Sizes marked ≥ are still at least that.",
        ),
        _ => UserError::with_next_step(
            "Mopper lost contact with the administrator helper while measuring.",
            "Sizes marked ≥ are still at least that.",
        ),
    }
}

fn classify_launch_tool(tool: &str, kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    #[cfg(windows)]
    let is_not_found = matches!(raw_os, Some(2 | 3)) || kind == ErrorKind::NotFound;
    #[cfg(not(windows))]
    let is_not_found = {
        let _ = raw_os;
        kind == ErrorKind::NotFound
    };
    if is_not_found {
        UserError::plain(format!(
            "Windows couldn't find the program needed to open {tool}."
        ))
    } else if kind == ErrorKind::PermissionDenied {
        UserError::plain(format!("Windows didn't allow Mopper to open {tool}."))
    } else {
        UserError::plain(format!("Windows couldn't open {tool}."))
    }
}

fn classify_history_read(kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    #[cfg(windows)]
    if let Some(code) = raw_os {
        if code == 5 {
            return UserError::plain("Windows refused access to the history file.");
        }
        if matches!(code, 32 | 33) {
            return UserError::plain("another program is using the history file.");
        }
        if matches!(code, 21 | 53 | 55) {
            return UserError::plain("the drive holding the history file isn't available.");
        }
    }
    #[cfg(not(windows))]
    let _ = raw_os;
    match kind {
        ErrorKind::PermissionDenied => {
            UserError::plain("Windows refused access to the history file.")
        }
        ErrorKind::WouldBlock => UserError::plain("another program is using the history file."),
        _ => UserError::plain("Windows couldn't read the history file."),
    }
}

fn classify_history_save(kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    #[cfg(windows)]
    if let Some(code) = raw_os {
        if code == 5 {
            return UserError::plain("Windows refused access to the history folder.");
        }
        if matches!(code, 32 | 33) {
            return UserError::plain("another program is using the history file.");
        }
        // ERROR_HANDLE_DISK_FULL (39), ERROR_DISK_FULL (112).
        if matches!(code, 39 | 112) {
            return UserError::plain("there isn't enough free space on the drive.");
        }
        if matches!(code, 21 | 53 | 55) {
            return UserError::plain("the drive holding the history folder isn't available.");
        }
    }
    #[cfg(not(windows))]
    let _ = raw_os;
    match kind {
        ErrorKind::PermissionDenied => {
            UserError::plain("Windows refused access to the history folder.")
        }
        ErrorKind::WouldBlock => UserError::plain("another program is using the history file."),
        ErrorKind::StorageFull => UserError::plain("there isn't enough free space on the drive."),
        ErrorKind::ReadOnlyFilesystem => UserError::plain("the drive is read-only."),
        _ => UserError::plain("Windows couldn't write the history file."),
    }
}

fn classify_history_delete(kind: ErrorKind, raw_os: Option<i32>) -> UserError {
    #[cfg(windows)]
    if let Some(code) = raw_os {
        if code == 5 {
            return UserError::plain("Windows refused access to the history file.");
        }
        if matches!(code, 32 | 33) {
            return UserError::plain("another program is using the history file.");
        }
        if matches!(code, 21 | 53 | 55) {
            return UserError::plain("the drive holding the history file isn't available.");
        }
    }
    #[cfg(not(windows))]
    let _ = raw_os;
    match kind {
        ErrorKind::PermissionDenied => {
            UserError::plain("Windows refused access to the history file.")
        }
        ErrorKind::WouldBlock => UserError::plain("another program is using the history file."),
        ErrorKind::ReadOnlyFilesystem => UserError::plain("the drive is read-only."),
        _ => UserError::plain("Windows couldn't delete the history file."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_io_error_maps_history_contexts_without_raw_leaks() {
        let denied = classify_io_error(
            &io::Error::new(ErrorKind::PermissionDenied, "os error 5: access denied"),
            IoContext::HistoryRead,
        );
        assert!(denied.message().contains("refused access"));
        assert!(!denied.message().contains("os error 5"));
        assert_eq!(denied.technical(), Some("os error 5: access denied"));

        let full = classify_io_error(
            &io::Error::new(ErrorKind::StorageFull, "os error 112: disk full"),
            IoContext::HistorySave,
        );
        assert!(full.message().contains("free space"));
        assert!(!full.message().contains("112"));
        assert_eq!(full.technical(), Some("os error 112: disk full"));

        let busy = classify_io_error(
            &io::Error::new(ErrorKind::WouldBlock, "os error 32: sharing violation"),
            IoContext::HistoryDelete,
        );
        assert!(busy.message().contains("another program"));
        assert!(!busy.message().contains("32"));
        assert_eq!(busy.technical(), Some("os error 32: sharing violation"));
    }

    #[test]
    fn user_error_message_never_includes_technical_details() {
        let err = UserError::with_next_step(
            "Mopper couldn't read this drive.",
            "Check that it's connected and ready.",
        )
        .with_technical("os error 1117: I/O device error");

        let msg = err.message();
        assert!(msg.contains("Mopper couldn't read this drive."));
        assert!(msg.contains("Check that it's connected and ready."));
        assert!(!msg.contains("1117"));
        assert!(!msg.contains("I/O device error"));
        assert_eq!(err.technical(), Some("os error 1117: I/O device error"));
    }

    #[test]
    fn classify_io_error_hides_raw_text_for_unknown_errors() {
        let raw = "raw os error 0xDEADBEEF: internal kernel failure";
        let io_err = io::Error::other(raw);
        let contexts = [
            IoContext::DriveRead,
            IoContext::CleanItem {
                name: "cache.dat".into(),
            },
            IoContext::OpenFolder {
                target: r"C:\Cache".into(),
            },
            IoContext::ListFolder {
                target: r"C:\Cache".into(),
            },
            IoContext::ReadFileDetails {
                name: "thumbcache_32.db".into(),
            },
            IoContext::ListRunningApps,
            IoContext::StartRecycleBin,
            IoContext::StartCleanThread,
            IoContext::StartRetryThread,
            IoContext::StartUninstallThread {
                app: "ExampleApp".into(),
            },
            IoContext::StartLeftoverLookupThread {
                app: "ExampleApp".into(),
            },
            IoContext::ReadUninstallEntry,
            IoContext::StartUninstaller,
            IoContext::StartDiskSpaceThread,
            IoContext::InspectFolder,
            IoContext::StartInspectThread,
            IoContext::StartLargestFilesThread,
            IoContext::ElevatedStart,
            IoContext::ElevatedPipe,
            IoContext::LaunchTool {
                tool: "File Explorer".into(),
            },
            IoContext::HistoryRead,
            IoContext::HistorySave,
            IoContext::HistoryDelete,
        ];

        for ctx in contexts {
            let classified = classify_io_error(&io_err, ctx.clone());
            let msg = classified.message();
            assert!(
                !msg.contains("DEADBEEF") && !msg.contains("internal kernel failure"),
                "raw io::Error leaked into default message for {ctx:?}: {msg}"
            );
            assert_eq!(
                classified.technical(),
                Some(raw),
                "raw io::Error missing from technical details for {ctx:?}"
            );
        }
    }

    #[test]
    fn classify_hresult_code_maps_known_and_unknown_without_hex_leak() {
        let unknown = classify_hresult_code(
            0x8000_4005,
            "Unspecified error",
            IoContext::CleanItem {
                name: "file.tmp".into(),
            },
        );
        assert!(
            !unknown.message().contains("0x80004005") && !unknown.message().contains("80004005"),
            "COM hex leaked into default message: {}",
            unknown.message()
        );
        assert!(
            unknown.message().contains("file.tmp"),
            "item name missing: {}",
            unknown.message()
        );
        assert_eq!(unknown.technical(), Some("Unspecified error (0x80004005)"));

        let win32_denied = classify_hresult_code(
            0x8007_0005,
            "Access is denied.",
            IoContext::CleanItem {
                name: "locked.dat".into(),
            },
        );
        assert!(
            !win32_denied.message().contains("0x80070005"),
            "Win32 HRESULT hex leaked: {}",
            win32_denied.message()
        );
        assert_eq!(
            win32_denied.technical(),
            Some("Access is denied. (0x80070005)")
        );
    }

    #[test]
    fn classify_inspect_folder_and_thread_spawn_errors_keep_raw_text_in_technical() {
        let denied = classify_io_error(
            &io::Error::new(ErrorKind::PermissionDenied, "os error 5: Access is denied"),
            IoContext::InspectFolder,
        );
        assert!(denied.message().contains("access denied"));
        assert!(denied.next_step.is_some());
        assert!(!denied.message().contains("os error 5"));
        assert_eq!(denied.technical(), Some("os error 5: Access is denied"));

        let missing = classify_io_error(
            &io::Error::new(ErrorKind::NotFound, "os error 3: path not found"),
            IoContext::InspectFolder,
        );
        assert!(missing.message().contains("wasn't found"));
        assert!(missing.next_step.is_some());
        assert!(!missing.message().contains("os error 3"));
        assert_eq!(missing.technical(), Some("os error 3: path not found"));

        let unreachable = classify_io_error(
            &io::Error::new(ErrorKind::NotConnected, "os error 53: bad netpath"),
            IoContext::InspectFolder,
        );
        assert!(unreachable.message().contains("drive"));
        assert!(unreachable.next_step.is_some());
        assert!(!unreachable.message().contains("os error 53"));
        assert_eq!(unreachable.technical(), Some("os error 53: bad netpath"));

        let inspect_thread = classify_io_error(
            &io::Error::other("os error 8: not enough memory"),
            IoContext::StartInspectThread,
        );
        assert!(inspect_thread
            .message()
            .contains("couldn't start measuring that folder"));
        assert!(inspect_thread.next_step.is_some());
        assert!(!inspect_thread.message().contains("os error 8"));
        assert_eq!(
            inspect_thread.technical(),
            Some("os error 8: not enough memory")
        );

        let largest_thread = classify_io_error(
            &io::Error::other("os error 1455: paging file too small"),
            IoContext::StartLargestFilesThread,
        );
        assert!(largest_thread
            .message()
            .contains("couldn't start scanning this drive"));
        assert!(largest_thread.next_step.is_some());
        assert!(!largest_thread.message().contains("1455"));
        assert_eq!(
            largest_thread.technical(),
            Some("os error 1455: paging file too small")
        );

        let preview_thread = classify_io_error(
            &io::Error::other("os error 1455: paging file too small"),
            IoContext::StartPreviewThread,
        );
        assert_eq!(
            preview_thread.message(),
            "Mopper couldn't start the file preview. Close other busy apps and try again."
        );
        assert!(preview_thread.next_step.is_some());
        assert!(!preview_thread.message().contains("1455"));
        assert_eq!(
            preview_thread.technical(),
            Some("os error 1455: paging file too small")
        );
    }

    #[test]
    fn copy_engine_sharing_and_denied_codes_keep_their_win32_numbers() {
        // `clean.rs` counts raw OS error 32 as "in use" and 5 as "denied"; the
        // shell's Recycle Bin reports the same things with its own codes.
        for (hr, want) in [
            (0x8027_0027, 32), // COPYENGINE_E_SHARING_VIOLATION_SRC
            (0x8027_0028, 32), // COPYENGINE_E_SHARING_VIOLATION_DEST
            (0x8027_0021, 5),  // COPYENGINE_E_ACCESS_DENIED_SRC
            (0x8027_0002, 5),  // COPYENGINE_E_REQUIRES_ELEVATION
            (0x8007_0020, 32), // HRESULT_FROM_WIN32(ERROR_SHARING_VIOLATION)
        ] {
            assert_eq!(
                io_error_from_hresult(hr, "").raw_os_error(),
                Some(want),
                "0x{hr:08X}"
            );
        }
        // Codes that mean something else stay unclassified.
        for hr in [0x8027_000A_u32, 0x8027_0008, 0x8027_0023] {
            assert_eq!(
                io_error_from_hresult(hr, "").raw_os_error(),
                None,
                "0x{hr:08X}"
            );
        }
    }

    #[test]
    fn classify_io_error_maps_known_drive_and_pipe_kinds() {
        let not_found = classify_io_error(
            &io::Error::new(ErrorKind::NotFound, "missing root"),
            IoContext::DriveRead,
        );
        assert!(not_found.message().contains("connected") || not_found.message().contains("found"));
        assert!(!not_found.message().contains("missing root"));
        assert_eq!(not_found.technical(), Some("missing root"));

        let broken_pipe = classify_io_error(
            &io::Error::new(ErrorKind::BrokenPipe, "pipe ended (os error 109)"),
            IoContext::ElevatedPipe,
        );
        assert!(broken_pipe.message().contains("Sizes marked ≥"));
        assert!(!broken_pipe.message().contains("109"));
        assert_eq!(broken_pipe.technical(), Some("pipe ended (os error 109)"));
    }

    #[test]
    fn classify_uninstaller_contexts_hide_raw_os_errors_and_preserve_technical() {
        let missing = classify_io_error(
            &io::Error::new(
                ErrorKind::NotFound,
                "The system cannot find the file specified. (os error 2)",
            ),
            IoContext::StartUninstaller,
        );
        assert_eq!(
            missing.message(),
            "The uninstaller Windows lists isn't there any more."
        );
        assert!(!missing.message().contains("os error 2"));
        assert_eq!(
            missing.technical(),
            Some("The system cannot find the file specified. (os error 2)")
        );

        let denied = classify_io_error(
            &io::Error::new(
                ErrorKind::PermissionDenied,
                "Access is denied. (os error 5)",
            ),
            IoContext::StartUninstaller,
        );
        assert_eq!(
            denied.message(),
            "Windows didn't allow starting its uninstaller (access denied)."
        );
        assert!(!denied.message().contains("os error 5"));
        assert_eq!(denied.technical(), Some("Access is denied. (os error 5)"));

        let reg_denied = classify_io_error(
            &io::Error::new(
                ErrorKind::PermissionDenied,
                "RegOpenKeyExW failed (os error 5)",
            ),
            IoContext::ReadUninstallEntry,
        );
        assert_eq!(
            reg_denied.message(),
            "Windows didn't let Mopper read its uninstall entry (access denied)."
        );
        assert!(!reg_denied.message().contains("RegOpenKeyExW"));
        assert_eq!(
            reg_denied.technical(),
            Some("RegOpenKeyExW failed (os error 5)")
        );

        let reg_other = classify_io_error(
            &io::Error::other("corrupt registry hive (os error 1016)"),
            IoContext::ReadUninstallEntry,
        );
        assert_eq!(
            reg_other.message(),
            "Windows didn't let Mopper read its uninstall entry."
        );
        assert!(!reg_other.message().contains("1016"));
        assert_eq!(
            reg_other.technical(),
            Some("corrupt registry hive (os error 1016)")
        );

        let leftover_thread = classify_io_error(
            &io::Error::other("failed to spawn thread: resource temporarily unavailable"),
            IoContext::StartLeftoverLookupThread {
                app: "ZzqPaint".into(),
            },
        );
        assert_eq!(
            leftover_thread.message(),
            "Windows no longer lists ZzqPaint. Mopper couldn't look for what it left. Scan again looks again."
        );
        assert!(!leftover_thread
            .message()
            .contains("resource temporarily unavailable"));
        assert_eq!(
            leftover_thread.technical(),
            Some("failed to spawn thread: resource temporarily unavailable")
        );
    }
}
