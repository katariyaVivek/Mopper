//! *Retry as administrator* (decision 20): measures, as administrator, only
//! the folders Windows refused to let Mopper list, and nothing else.
//!
//! Mopper starts a second copy of itself through Windows' consent prompt
//! (`mopper.exe --measure-as-admin <pipe> <pid>`). That copy only lists
//! folders, the same way the scan does (`walk::Walker`): it opens nothing for
//! writing, deletes nothing and writes no file. It gets the folders to
//! measure, and sends back sizes, over a named pipe that this process
//! created first (so no other program can be the server) and that only
//! accepts local clients. Each side checks the other's process ID before
//! anything is sent: the helper that Windows started for us, and the Mopper
//! that started it. Only sizes and counts come back, never file names.
//! Declining the prompt changes nothing.

#[cfg(any(windows, test))]
use crate::walk::{Counters, Walker};
use std::io;
#[cfg(any(windows, test))]
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
#[cfg(any(windows, test))]
use std::sync::{Condvar, Mutex};

/// One folder to measure, with the rule's age limit (Unix time; 0 = count
/// everything), so it is measured exactly as the scan would have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub path: PathBuf,
    pub older_than: u64,
}

/// What could be read as administrator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Measured {
    pub bytes: u64,
    pub files: u64,
    pub newest: u64,
    /// Folders that even an administrator couldn't list: the folder
    /// itself, when `listed` is false, and any inside it.
    pub unreadable: u32,
    /// Whether the folder itself could be listed. Some folders are
    /// SYSTEM's alone (System Volume Information): an administrator is
    /// refused them too, and they stay marked as not read.
    pub listed: bool,
}

/// Why measuring as administrator did not finish all folders.
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// The consent prompt was declined.
    #[cfg_attr(not(windows), allow(dead_code))]
    Declined,
    /// Stopped at the user's request before all folders finished.
    #[cfg_attr(not(windows), allow(dead_code))]
    Cancelled,
    /// The helper stopped responding before finishing.
    #[cfg_attr(not(windows), allow(dead_code))]
    TimedOut,
    /// Anything else, in plain English with optional collapsed technical details.
    Failed(crate::errors::UserError),
}

/// Cooperative cancel handle shared between the UI thread and an in-flight
/// elevated retry. On Windows, cancelling also signals a kernel event to wake
/// `WaitForMultipleObjects` immediately.
#[derive(Clone)]
pub struct RetryCancel {
    flag: Arc<AtomicBool>,
    #[cfg(windows)]
    event: Arc<win::CancelEvent>,
}

impl Default for RetryCancel {
    fn default() -> Self {
        Self::new()
    }
}

impl RetryCancel {
    pub fn new() -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(false)),
            #[cfg(windows)]
            event: Arc::new(win::CancelEvent::new()),
        }
    }

    pub fn cancel(&self) {
        self.flag.store(true, Relaxed);
        #[cfg(windows)]
        self.event.signal();
    }

    #[cfg(any(windows, test))]
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Relaxed)
    }
}

/// Prefix of every pipe name; the helper connects to nothing else.
#[cfg(any(windows, test))]
const PIPE_PREFIX: &str = r"\\.\pipe\mopper-retry-";
#[cfg(any(windows, test))]
const MAGIC: &[u8; 8] = b"MOPRTRY3";
/// Frame tag preceding a `Measured` record in the helper's response stream.
#[cfg(any(windows, test))]
pub const FRAME_RESULT: u8 = 0x01;
/// Single-byte keepalive frame sent while a directory walk is making progress.
#[cfg(any(windows, test))]
pub const FRAME_HEARTBEAT: u8 = 0x02;
/// Single-byte cancel signal sent from parent to helper over the duplex pipe.
#[cfg(any(windows, test))]
pub const CANCEL_BYTE: u8 = 0x18;
/// Far more than a real PC has; a bigger list is refused as malformed.
#[cfg(any(windows, test))]
const MAX_JOBS: usize = 100_000;
/// Windows' longest path, in UTF-16 units.
#[cfg(any(windows, test))]
const MAX_PATH_UNITS: usize = 32_767;
#[cfg(any(windows, test))]
const RESULT_LEN: usize = 8 * 3 + 4 + 1;
/// Bounded idle timeout for each pipe I/O wait (milliseconds).
#[cfg(windows)]
const IO_TIMEOUT_MS: u32 = 60_000;
/// How often the helper checks walk progress to send a keepalive heartbeat.
#[cfg(windows)]
const HEARTBEAT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);
/// Bounded timeout for sending `CANCEL_BYTE` before disconnecting the pipe.
#[cfg(windows)]
const CANCEL_WRITE_TIMEOUT_MS: u32 = 1_000;

#[cfg(any(windows, test))]
fn path_units(p: &std::path::Path) -> Vec<u16> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        p.as_os_str().encode_wide().collect()
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStrExt;
        p.as_os_str().as_bytes().iter().map(|&b| b as u16).collect()
    }
}

#[cfg(any(windows, test))]
fn path_from_units(u: &[u16]) -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        Ok(std::ffi::OsString::from_wide(u).into())
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStringExt;
        let bytes = u
            .iter()
            .map(|&c| u8::try_from(c))
            .collect::<Result<Vec<u8>, _>>()
            .map_err(|_| bad("path unit out of range"))?;
        Ok(std::ffi::OsString::from_vec(bytes).into())
    }
}

#[cfg(any(windows, test))]
fn bad(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("malformed request: {what}"),
    )
}

#[cfg(any(windows, test))]
fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

#[cfg(any(windows, test))]
fn read_u64(r: &mut impl Read) -> io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

/// The folders to measure, as Mopper sends them to the helper.
#[cfg(any(windows, test))]
fn write_jobs(w: &mut impl Write, jobs: &[Job]) -> io::Result<()> {
    let mut buf = Vec::with_capacity(16 + jobs.len() * 64);
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&(jobs.len() as u32).to_le_bytes());
    for j in jobs {
        let u = path_units(&j.path);
        buf.extend_from_slice(&j.older_than.to_le_bytes());
        buf.extend_from_slice(&(u.len() as u32).to_le_bytes());
        u.iter()
            .for_each(|c| buf.extend_from_slice(&c.to_le_bytes()));
    }
    w.write_all(&buf)?;
    w.flush()
}

/// Returns true only for local drive paths without parent-directory traversal.
/// On Windows this requires a `Disk` (`C:\...`) or `VerbatimDisk` (`\\?\C:\...`)
/// prefix followed by a root directory, rejecting UNC shares, device namespaces,
/// volume GUID paths, drive-relative paths, and `..` components.
#[cfg(any(windows, test))]
fn is_local_job_path(path: &std::path::Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let mut comps = path.components();
        let Some(Component::Prefix(prefix)) = comps.next() else {
            return false;
        };
        let drive = match prefix.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => d,
            _ => return false,
        };
        if !matches!(comps.next(), Some(Component::RootDir)) {
            return false;
        }
        if comps.any(|c| {
            matches!(c, Component::ParentDir) || matches!(c, Component::Normal(s) if s == "..")
        }) {
            return false;
        }
        // A mapped network share can also have a drive letter. Only accept
        // known local drive kinds, refusing unavailable or unrecognized roots.
        let root = [drive as u16, b':' as u16, b'\\' as u16, 0];
        let kind = unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) };
        local_drive_kind(kind)
    }
    #[cfg(not(windows))]
    {
        use std::path::Component;
        path.is_absolute() && !path.components().any(|c| matches!(c, Component::ParentDir))
    }
}

#[cfg(any(windows, test))]
fn local_drive_kind(kind: u32) -> bool {
    matches!(kind, 2 | 3 | 5 | 6) // removable, fixed, optical, RAM disk
}

/// The helper's side: reads the request and refuses anything malformed:
/// a wrong header, too many folders, an over-long or non-local path.
#[cfg(any(windows, test))]
fn read_jobs(r: &mut impl Read) -> io::Result<Vec<Job>> {
    let mut m = [0u8; 8];
    r.read_exact(&mut m)?;
    if &m != MAGIC {
        return Err(bad("header"));
    }
    let n = read_u32(r)? as usize;
    if n > MAX_JOBS {
        return Err(bad("too many folders"));
    }
    let mut jobs = Vec::with_capacity(n);
    for _ in 0..n {
        let older_than = read_u64(r)?;
        let len = read_u32(r)? as usize;
        if len == 0 || len > MAX_PATH_UNITS {
            return Err(bad("path length"));
        }
        let mut raw = vec![0u8; len * 2];
        r.read_exact(&mut raw)?;
        let units: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        let path = path_from_units(&units)?;
        if !is_local_job_path(&path) {
            return Err(bad("non-local path"));
        }
        jobs.push(Job { path, older_than });
    }
    Ok(jobs)
}

/// Writes the streaming answer header: magic + total expected folder count.
#[cfg(any(windows, test))]
pub fn write_result_header(w: &mut impl Write, count: usize) -> io::Result<()> {
    let mut buf = [0u8; 12];
    buf[..8].copy_from_slice(MAGIC);
    buf[8..12].copy_from_slice(&(count as u32).to_le_bytes());
    w.write_all(&buf)?;
    w.flush()
}

/// Writes a single folder measurement record preceded by `FRAME_RESULT` and
/// flushes immediately so the parent receives live per-folder progress.
#[cfg(any(windows, test))]
pub fn write_one_result(w: &mut impl Write, m: &Measured) -> io::Result<()> {
    let mut buf = [0u8; 1 + RESULT_LEN];
    buf[0] = FRAME_RESULT;
    buf[1..9].copy_from_slice(&m.bytes.to_le_bytes());
    buf[9..17].copy_from_slice(&m.files.to_le_bytes());
    buf[17..25].copy_from_slice(&m.newest.to_le_bytes());
    buf[25..29].copy_from_slice(&m.unreadable.to_le_bytes());
    buf[29] = m.listed as u8;
    w.write_all(&buf)?;
    w.flush()
}

/// Writes a single `FRAME_HEARTBEAT` byte to keep the pipe alive while a long
/// directory walk is actively making progress.
#[cfg(any(windows, test))]
pub fn write_heartbeat(w: &mut impl Write) -> io::Result<()> {
    w.write_all(&[FRAME_HEARTBEAT])?;
    w.flush()
}

/// Reads and validates the streaming answer header.
#[cfg(any(windows, test))]
pub fn read_result_header(r: &mut impl Read, expected: usize) -> io::Result<()> {
    let mut m = [0u8; 8];
    r.read_exact(&mut m)?;
    if &m != MAGIC {
        return Err(bad("answer header"));
    }
    if read_u32(r)? as usize != expected {
        return Err(bad("answer count"));
    }
    Ok(())
}

/// Reads and validates a single streamed `Measured` payload (after its
/// `FRAME_RESULT` tag has been consumed).
#[cfg(any(windows, test))]
pub fn read_one_result(r: &mut impl Read) -> io::Result<Measured> {
    let (bytes, files, newest, unreadable) =
        (read_u64(r)?, read_u64(r)?, read_u64(r)?, read_u32(r)?);
    let mut flag = [0u8; 1];
    r.read_exact(&mut flag)?;
    let listed = match flag[0] {
        0 => false,
        1 => true,
        _ => return Err(bad("answer flag")),
    };
    Ok(Measured {
        bytes,
        files,
        newest,
        unreadable,
        listed,
    })
}

/// Reads the next `Measured` record from the framed response stream, skipping
/// any interleaved `FRAME_HEARTBEAT` bytes and rejecting unknown frame tags.
#[cfg(any(windows, test))]
pub fn read_next_result(r: &mut impl Read) -> io::Result<Measured> {
    let mut tag = [0u8; 1];
    loop {
        r.read_exact(&mut tag)?;
        match tag[0] {
            FRAME_HEARTBEAT => continue,
            FRAME_RESULT => return read_one_result(r),
            _ => return Err(bad("answer frame")),
        }
    }
}

/// Writes the cooperative cancel signal byte to the pipe.
#[cfg(test)]
pub fn write_cancel(w: &mut impl Write) -> io::Result<()> {
    w.write_all(&[CANCEL_BYTE])?;
    w.flush()
}

/// The helper's answer: one result per folder, in the order asked.
#[cfg(test)]
pub fn write_results(w: &mut impl Write, results: &[Measured]) -> io::Result<()> {
    write_result_header(w, results.len())?;
    for m in results {
        write_one_result(w, m)?;
    }
    Ok(())
}

/// Mopper's side: exactly `n` results, or an error.
#[cfg(test)]
pub fn read_results(r: &mut impl Read, n: usize) -> io::Result<Vec<Measured>> {
    read_result_header(r, n)?;
    (0..n).map(|_| read_next_result(r)).collect()
}

/// Validates that `path` and every ancestor on the way to it is a real local
/// directory (not a symlink or NTFS junction; cloud placeholders are allowed) and pins an open directory handle
/// to close the TOCTOU window before walking.
#[cfg(any(windows, test))]
fn pin_local_job_dir(path: &std::path::Path) -> Option<crate::platform::Held> {
    if !is_local_job_path(path) {
        return None;
    }
    // Refuse junctions and links only, like the scan: a OneDrive or other
    // cloud placeholder folder is a reparse point too, and the scan measures
    // inside it, so the helper must be able to as well.
    crate::platform::check_link_chain(path).ok()?;
    let held = crate::platform::pin_no_links(path).ok()?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        let real = crate::platform::final_path(held.as_raw_handle())?;
        if !is_local_job_path(&real) {
            return None;
        }
    }
    Some(held)
}

/// Lists each folder the way the scan does, streaming each completed folder to
/// `on_measured` and checking `cancel` between folders and inside `Walker::walk`.
/// Updates `counters` atomically during traversal so a heartbeat thread can
/// verify live progress. Never emits a half-walked folder if `cancel` is
/// triggered mid-walk.
#[cfg(any(windows, test))]
pub fn measure_streaming(
    jobs: &[Job],
    cancel: &AtomicBool,
    counters: &Counters,
    mut on_measured: impl FnMut(usize, Measured) -> io::Result<()>,
) -> io::Result<usize> {
    let mut completed = 0usize;
    for (idx, j) in jobs.iter().enumerate() {
        if cancel.load(Relaxed) {
            break;
        }
        let Some(held) = pin_local_job_dir(&j.path) else {
            on_measured(
                idx,
                Measured {
                    unreadable: 1,
                    listed: false,
                    ..Default::default()
                },
            )?;
            completed += 1;
            continue;
        };
        let n = {
            let _held = held;
            let w = Walker {
                cancel,
                counters,
                keep_min: u64::MAX,
                max_depth: usize::MAX,
                older_than: j.older_than,
                denied: None,
            };
            w.walk(&j.path, String::new())
        };
        if cancel.load(Relaxed) {
            break;
        }
        // The walk marks the folder itself `denied` only when it couldn't
        // list it at all.
        let m = Measured {
            bytes: n.bytes,
            files: n.files,
            newest: n.newest,
            unreadable: n.unreadable,
            listed: !n.denied,
        };
        on_measured(idx, m)?;
        completed += 1;
    }
    Ok(completed)
}

/// Combined progress counter used to gate keepalive heartbeats so a stalled
/// helper stops emitting heartbeats and still triggers the idle timeout.
#[cfg(any(windows, test))]
fn counter_progress(counters: &Counters) -> u64 {
    counters
        .dirs
        .load(Relaxed)
        .wrapping_add(counters.files.load(Relaxed))
        .wrapping_add(counters.denied.load(Relaxed))
}

/// Spawns a lightweight thread that wakes every `interval` and sends
/// `FRAME_HEARTBEAT` through `writer` only if `counters` advanced since the
/// previous tick. Wakes immediately when `stop` is signaled.
#[cfg(any(windows, test))]
fn spawn_heartbeat_thread<W: Write + Send + 'static>(
    writer: Arc<Mutex<W>>,
    counters: Arc<Counters>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    stop: Arc<(Mutex<bool>, Condvar)>,
    interval: std::time::Duration,
) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("mopper-retry-hb".into())
        .spawn(move || {
            let mut last = counter_progress(&counters);
            loop {
                {
                    let guard = stop.0.lock().unwrap_or_else(|e| e.into_inner());
                    let (guard, _) = stop
                        .1
                        .wait_timeout_while(guard, interval, |stopped| !*stopped)
                        .unwrap_or_else(|e| e.into_inner());
                    if *guard || done.load(Relaxed) || cancel.load(Relaxed) {
                        break;
                    }
                }
                let now = counter_progress(&counters);
                if now == last {
                    continue;
                }
                last = now;
                let mut w = writer.lock().unwrap_or_else(|e| e.into_inner());
                if done.load(Relaxed) || cancel.load(Relaxed) {
                    break;
                }
                if write_heartbeat(&mut *w).is_err() {
                    break;
                }
            }
        })
        .ok()
}

/// Lists each folder the way the scan does, without keeping a tree: links
/// are not followed, nothing is opened except to list it.
#[cfg(test)]
fn measure(jobs: &[Job]) -> Vec<Measured> {
    let cancel = AtomicBool::new(false);
    let counters = Counters::default();
    let mut out = Vec::with_capacity(jobs.len());
    let _ = measure_streaming(jobs, &cancel, &counters, |_, m| {
        out.push(m);
        Ok(())
    });
    out
}

/// Whether *Retry as administrator* can help: on Windows, when Mopper isn't
/// already running as administrator (then nothing more could be read).
pub fn available() -> bool {
    cfg!(windows) && !crate::platform::is_elevated()
}

/// `mopper.exe --measure-as-admin <pipe> <pid>`: the helper. Returns the
/// process exit code. Connects only to a pipe named like Mopper's, held by
/// the given process, and only answers a well-formed request.
pub fn helper_main(args: &[String]) -> i32 {
    let (Some(pipe), Some(pid)) = (
        args.first(),
        args.get(1).and_then(|p| p.parse::<u32>().ok()),
    ) else {
        return 2;
    };
    match serve_one(pipe, pid) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

/// A pipe name Mopper made: the prefix, then only letters, digits and '-'.
#[cfg(any(windows, test))]
fn valid_pipe_name(name: &str) -> bool {
    name.strip_prefix(PIPE_PREFIX).is_some_and(|rest| {
        !rest.is_empty()
            && rest.len() <= 64
            && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

#[cfg(windows)]
fn serve_one(pipe: &str, parent: u32) -> io::Result<()> {
    let mut f = win::connect(pipe, parent)?;
    let jobs = read_jobs(&mut f)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let watcher = win::spawn_cancel_watcher(&f, cancel.clone(), done.clone());
    let stop = Arc::new((Mutex::new(false), Condvar::new()));
    let pipe_out = Arc::new(Mutex::new(f));
    let mut heartbeat = None;
    let res = (|| -> io::Result<()> {
        {
            let mut w = pipe_out.lock().unwrap_or_else(|e| e.into_inner());
            write_result_header(&mut *w, jobs.len())?;
        }
        let counters = Arc::new(Counters::default());
        heartbeat = spawn_heartbeat_thread(
            pipe_out.clone(),
            counters.clone(),
            cancel.clone(),
            done.clone(),
            stop.clone(),
            HEARTBEAT_INTERVAL,
        );
        measure_streaming(&jobs, &cancel, &counters, |_, m| {
            let mut w = pipe_out.lock().unwrap_or_else(|e| e.into_inner());
            write_one_result(&mut *w, &m)
        })?;
        Ok(())
    })();
    done.store(true, Relaxed);
    {
        let mut stopped = stop.0.lock().unwrap_or_else(|e| e.into_inner());
        *stopped = true;
        stop.1.notify_all();
    }
    if let Some(h) = heartbeat {
        let _ = h.join();
    }
    if let Some(h) = watcher {
        let _ = h.join();
    }
    drop(pipe_out);
    res
}

#[cfg(not(windows))]
fn serve_one(_pipe: &str, _parent: u32) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "only on Windows",
    ))
}

/// Measures `jobs` as administrator, streaming each completed folder to
/// `on_measured` and stopping promptly if `cancel` is triggered.
pub fn retry_streaming_dyn(
    jobs: &[Job],
    cancel: &RetryCancel,
    on_measured: &mut dyn FnMut(usize, Measured),
) -> Result<usize, Failure> {
    retry_streaming_with(
        jobs,
        true,
        cancel,
        |pipe, pid| vec!["--measure-as-admin".into(), pipe.into(), pid.to_string()],
        on_measured,
    )
}

/// `retry`, with how the helper is started: `elevate` false starts it as a
/// normal child (tests), and `args` gives its command line (tests run the
/// test binary's helper instead of `--measure-as-admin`).
#[cfg(all(test, windows))]
fn retry_with(
    jobs: &[Job],
    elevate: bool,
    args: impl Fn(&str, u32) -> Vec<String>,
) -> Result<Vec<Measured>, Failure> {
    let cancel = RetryCancel::new();
    let mut out = Vec::with_capacity(jobs.len());
    retry_streaming_with(jobs, elevate, &cancel, args, &mut |_, m| out.push(m))?;
    Ok(out)
}

#[cfg(windows)]
fn retry_streaming_with(
    jobs: &[Job],
    elevate: bool,
    cancel: &RetryCancel,
    args: impl Fn(&str, u32) -> Vec<String>,
    on_measured: &mut dyn FnMut(usize, Measured),
) -> Result<usize, Failure> {
    win::retry_streaming(jobs, elevate, cancel, &args, on_measured)
}

#[cfg(not(windows))]
fn retry_streaming_with(
    _jobs: &[Job],
    _elevate: bool,
    _cancel: &RetryCancel,
    _args: impl Fn(&str, u32) -> Vec<String>,
    _on_measured: &mut dyn FnMut(usize, Measured),
) -> Result<usize, Failure> {
    Err(Failure::Failed(crate::errors::UserError::with_next_step(
        "Measuring as administrator only works on Windows.",
        "Sizes marked ≥ are still at least that.",
    )))
}

#[cfg(windows)]
mod win {
    use super::*;
    use crate::platform;
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Security::Authorization::*;
    use windows_sys::Win32::Security::*;
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::Pipes::*;
    use windows_sys::Win32::System::Threading::*;
    use windows_sys::Win32::System::IO::*;

    fn last_error(what: &str) -> io::Error {
        let e = io::Error::last_os_error();
        // The other end closing the pipe, however Windows words it.
        let closed = [ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED]
            .iter()
            .any(|&c| e.raw_os_error() == Some(c as i32));
        io::Error::new(
            if closed {
                io::ErrorKind::BrokenPipe
            } else {
                e.kind()
            },
            format!("{what}: {e}"),
        )
    }

    /// The helper ending before it answered (it refused the pipe, or it
    /// failed) reads as a closed pipe or a short answer.
    fn lost(e: io::Error) -> Failure {
        Failure::Failed(crate::errors::classify_io_error(
            &e,
            crate::errors::IoContext::ElevatedPipe,
        ))
    }

    /// Owns a handle and closes it.
    struct Owned(HANDLE);
    impl Drop for Owned {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    /// Manual-reset Windows event used to wake `WaitForMultipleObjects` on cancel.
    pub(super) struct CancelEvent(HANDLE);
    // SAFETY: A Windows event HANDLE can be signalled and waited on from any thread.
    unsafe impl Send for CancelEvent {}
    unsafe impl Sync for CancelEvent {}
    impl CancelEvent {
        pub(super) fn new() -> Self {
            let h = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            Self(h)
        }
        pub(super) fn signal(&self) {
            if !self.0.is_null() {
                unsafe { SetEvent(self.0) };
            }
        }
        pub(super) fn handle(&self) -> HANDLE {
            self.0
        }
    }
    impl Drop for CancelEvent {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    /// Owns a buffer allocated by Win32 (`LocalAlloc`) and frees it with `LocalFree`.
    struct LocalAllocMem(HLOCAL);
    impl Drop for LocalAllocMem {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { LocalFree(self.0) };
            }
        }
    }

    /// Watches the helper's pipe with non-blocking `PeekNamedPipe` so a parent
    /// cancel byte or disconnect sets `cancel = true` without blocking `WriteFile`.
    pub(super) fn spawn_cancel_watcher(
        pipe: &std::fs::File,
        cancel: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
    ) -> Option<std::thread::JoinHandle<()>> {
        use std::os::windows::io::AsRawHandle;
        let raw = pipe.as_raw_handle() as usize;
        std::thread::Builder::new()
            .name("mopper-retry-watch".into())
            .spawn(move || {
                let h = raw as HANDLE;
                let mut byte = [0u8; 1];
                let mut read = 0u32;
                let mut avail = 0u32;
                while !done.load(Relaxed) && !cancel.load(Relaxed) {
                    let ok = unsafe {
                        PeekNamedPipe(
                            h,
                            byte.as_mut_ptr() as *mut _,
                            1,
                            &mut read,
                            &mut avail,
                            std::ptr::null_mut(),
                        )
                    };
                    if ok == 0 || (avail > 0 && (read == 0 || byte[0] == CANCEL_BYTE)) {
                        cancel.store(true, Relaxed);
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            })
            .ok()
    }

    /// Formats the current process token's user SID as an SDDL SID string (e.g. `S-1-5-21-...`).
    fn current_user_sid() -> io::Result<String> {
        let mut token = std::ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(last_error("open process token"));
        }
        let token = Owned(token);

        let mut needed = 0u32;
        unsafe {
            GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        }
        if needed < std::mem::size_of::<TOKEN_USER>() as u32 {
            return Err(last_error("token user size"));
        }

        let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        let mut buf = vec![0usize; words];
        let buf_bytes = (buf.len() * std::mem::size_of::<usize>()) as u32;
        if unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buf.as_mut_ptr().cast(),
                buf_bytes,
                &mut needed,
            )
        } == 0
        {
            return Err(last_error("token user"));
        }

        let sid = unsafe { (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid };
        if sid.is_null() {
            return Err(io::Error::other("token user SID is null"));
        }

        let mut sid_ptr: windows_sys::core::PWSTR = std::ptr::null_mut();
        if unsafe { ConvertSidToStringSidW(sid, &mut sid_ptr) } == 0 || sid_ptr.is_null() {
            return Err(last_error("format user sid"));
        }
        let _sid_mem = LocalAllocMem(sid_ptr.cast());

        let mut len = 0usize;
        unsafe {
            while *sid_ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(sid_ptr, len);
            String::from_utf16(slice)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-16 user SID"))
        }
    }

    /// Builds a protected DACL granting full access only to `SYSTEM`,
    /// `BUILTIN\Administrators`, and the current process user.
    fn pipe_security_descriptor() -> io::Result<LocalAllocMem> {
        let user_sid = current_user_sid()?;
        let sddl = platform::wide(format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{user_sid})"));
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        } == 0
            || sd.is_null()
        {
            return Err(last_error("pipe security descriptor"));
        }
        Ok(LocalAllocMem(sd))
    }

    /// The helper's end: the pipe Mopper (`parent`) created, opened for
    /// ordinary blocking reads and writes.
    pub(super) fn connect(name: &str, parent: u32) -> io::Result<std::fs::File> {
        if !valid_pipe_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a Mopper pipe name",
            ));
        }
        let n = platform::wide(name);
        let h = unsafe {
            CreateFileW(
                n.as_ptr(),
                FILE_GENERIC_READ | FILE_GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_error("open pipe"));
        }
        let owned = Owned(h);
        unsafe {
            if GetFileType(h) != FILE_TYPE_PIPE {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a pipe"));
            }
            let mut server = 0u32;
            if GetNamedPipeServerProcessId(h, &mut server) == 0 {
                return Err(last_error("pipe server"));
            }
            if server != parent {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "the pipe belongs to another program",
                ));
            }
        }
        std::mem::forget(owned);
        Ok(unsafe { std::fs::File::from_raw_handle(h as _) })
    }

    /// A random enough pipe name: the name isn't what keeps other programs
    /// out (the first-instance flag and the process checks are), it only
    /// keeps two Moppers apart.
    fn pipe_name() -> String {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        h.write_u32(std::process::id());
        format!("{PIPE_PREFIX}{}-{:016x}", std::process::id(), h.finish())
    }

    /// Mopper's end of the pipe, used with overlapped I/O so it can also
    /// watch the helper process.
    struct Server {
        pipe: Owned,
        event: Owned,
    }

    impl Server {
        fn create(name: &str) -> io::Result<Server> {
            let n = platform::wide(name);
            let sd = pipe_security_descriptor()?;
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: 0,
            };
            let pipe = unsafe {
                CreateNamedPipeW(
                    n.as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    64 * 1024,
                    64 * 1024,
                    0,
                    &sa,
                )
            };
            drop(sd);
            if pipe == INVALID_HANDLE_VALUE {
                return Err(last_error("create pipe"));
            }
            let pipe = Owned(pipe);
            let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if event.is_null() {
                return Err(last_error("create event"));
            }
            Ok(Server {
                pipe,
                event: Owned(event),
            })
        }

        fn overlapped(&self) -> OVERLAPPED {
            let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
            ov.hEvent = self.event.0;
            unsafe { ResetEvent(self.event.0) };
            ov
        }

        /// Waits for the helper to connect, or for cancel / helper exit, at most
        /// `timeout_ms`. Returns the connected client's process ID.
        fn accept(&self, helper: HANDLE, cancel: &RetryCancel, timeout_ms: u32) -> io::Result<u32> {
            if cancel.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            let mut ov = self.overlapped();
            unsafe {
                if ConnectNamedPipe(self.pipe.0, &mut ov) == 0 {
                    match GetLastError() {
                        ERROR_PIPE_CONNECTED => {}
                        ERROR_IO_PENDING => {
                            let cancel_h = cancel.event.handle();
                            let w = if !cancel_h.is_null() {
                                let handles = [self.event.0, cancel_h, helper];
                                WaitForMultipleObjects(3, handles.as_ptr(), 0, timeout_ms)
                            } else {
                                let handles = [self.event.0, helper];
                                WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms)
                            };
                            if w != WAIT_OBJECT_0 {
                                CancelIoEx(self.pipe.0, &ov);
                                let mut n = 0;
                                GetOverlappedResult(self.pipe.0, &ov, &mut n, 1);
                                DisconnectNamedPipe(self.pipe.0);
                                let helper_idx = if !cancel_h.is_null() {
                                    WAIT_OBJECT_0 + 2
                                } else {
                                    WAIT_OBJECT_0 + 1
                                };
                                if !cancel_h.is_null() && w == WAIT_OBJECT_0 + 1 {
                                    return Err(io::Error::new(
                                        io::ErrorKind::Interrupted,
                                        "cancelled",
                                    ));
                                }
                                return Err(if w == WAIT_TIMEOUT {
                                    io::Error::new(
                                        io::ErrorKind::TimedOut,
                                        "the measuring helper didn't connect in time",
                                    )
                                } else if w == helper_idx {
                                    io::Error::new(
                                        io::ErrorKind::BrokenPipe,
                                        "the measuring helper ended before it connected",
                                    )
                                } else {
                                    io::Error::other(format!(
                                        "waiting for the measuring helper: {}",
                                        io::Error::last_os_error()
                                    ))
                                });
                            }
                            let mut n = 0;
                            if GetOverlappedResult(self.pipe.0, &ov, &mut n, 0) == 0 {
                                return Err(last_error("connect"));
                            }
                        }
                        _ => return Err(last_error("connect")),
                    }
                }
                let mut client = 0u32;
                if GetNamedPipeClientProcessId(self.pipe.0, &mut client) == 0 {
                    return Err(last_error("pipe client"));
                }
                Ok(client)
            }
        }

        /// One read or write with bounded `WaitForMultipleObjects` watching the
        /// overlapped I/O event, parent cancel event, and helper process handle.
        /// On cancellation, leaves the pipe connected so `retry_streaming` can
        /// deliver `CANCEL_BYTE` before disconnecting.
        fn io(
            &self,
            buf: *mut u8,
            len: u32,
            write: bool,
            helper: HANDLE,
            cancel: &RetryCancel,
            timeout_ms: u32,
        ) -> io::Result<usize> {
            if cancel.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            let mut ov = self.overlapped();
            let mut n = 0u32;
            unsafe {
                let ok = if write {
                    WriteFile(self.pipe.0, buf, len, &mut n, &mut ov)
                } else {
                    ReadFile(self.pipe.0, buf, len, &mut n, &mut ov)
                };
                if ok == 0 {
                    if GetLastError() != ERROR_IO_PENDING {
                        return Err(last_error(if write { "write" } else { "read" }));
                    }
                    let cancel_h = cancel.event.handle();
                    let w = if !cancel_h.is_null() {
                        let handles = [self.event.0, cancel_h, helper];
                        WaitForMultipleObjects(3, handles.as_ptr(), 0, timeout_ms)
                    } else {
                        let handles = [self.event.0, helper];
                        WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms)
                    };
                    if w != WAIT_OBJECT_0 {
                        CancelIoEx(self.pipe.0, &ov);
                        let mut ignored = 0u32;
                        GetOverlappedResult(self.pipe.0, &ov, &mut ignored, 1);
                        let helper_idx = if !cancel_h.is_null() {
                            WAIT_OBJECT_0 + 2
                        } else {
                            WAIT_OBJECT_0 + 1
                        };
                        if !cancel_h.is_null() && w == WAIT_OBJECT_0 + 1 {
                            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                        }
                        if w == WAIT_TIMEOUT {
                            DisconnectNamedPipe(self.pipe.0);
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "the measuring helper timed out",
                            ));
                        }
                        if w == helper_idx {
                            return Err(io::Error::new(
                                io::ErrorKind::BrokenPipe,
                                "the measuring helper stopped before it answered",
                            ));
                        }
                        DisconnectNamedPipe(self.pipe.0);
                        return Err(last_error(if write { "write" } else { "read" }));
                    }
                    if GetOverlappedResult(self.pipe.0, &ov, &mut n, 0) == 0 {
                        return Err(last_error(if write { "write" } else { "read" }));
                    }
                }
            }
            Ok(n as usize)
        }

        /// Writes `CANCEL_BYTE` directly over the still-connected pipe without
        /// checking `RetryCancel`, bounded by `timeout_ms` or helper exit.
        fn write_cancel_byte(&self, helper: HANDLE, timeout_ms: u32) -> io::Result<()> {
            let byte = [CANCEL_BYTE];
            let mut ov = self.overlapped();
            let mut n = 0u32;
            unsafe {
                let ok = WriteFile(self.pipe.0, byte.as_ptr(), 1, &mut n, &mut ov);
                if ok == 0 {
                    if GetLastError() != ERROR_IO_PENDING {
                        return Err(last_error("write cancel"));
                    }
                    let handles = [self.event.0, helper];
                    let w = WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms);
                    if w != WAIT_OBJECT_0 {
                        CancelIoEx(self.pipe.0, &ov);
                        let mut ignored = 0u32;
                        GetOverlappedResult(self.pipe.0, &ov, &mut ignored, 1);
                        if w == WAIT_TIMEOUT {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "timed out sending cancel",
                            ));
                        }
                        if w == WAIT_OBJECT_0 + 1 {
                            return Err(io::Error::new(
                                io::ErrorKind::BrokenPipe,
                                "the measuring helper stopped before cancel",
                            ));
                        }
                        return Err(last_error("write cancel"));
                    }
                    if GetOverlappedResult(self.pipe.0, &ov, &mut n, 0) == 0 {
                        return Err(last_error("write cancel"));
                    }
                }
            }
            if n == 1 {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "short cancel write",
                ))
            }
        }
    }

    struct ServerIo<'a> {
        server: &'a Server,
        helper: HANDLE,
        cancel: &'a RetryCancel,
        timeout_ms: u32,
    }

    impl Read for ServerIo<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let len = buf.len().min(u32::MAX as usize) as u32;
            self.server.io(
                buf.as_mut_ptr(),
                len,
                false,
                self.helper,
                self.cancel,
                self.timeout_ms,
            )
        }
    }

    impl Write for ServerIo<'_> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let len = buf.len().min(u32::MAX as usize) as u32;
            self.server.io(
                buf.as_ptr() as *mut u8,
                len,
                true,
                self.helper,
                self.cancel,
                self.timeout_ms,
            )
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn quote(a: &str) -> String {
        if !a.is_empty() && !a.contains([' ', '\t', '"']) {
            a.to_string()
        } else {
            format!("\"{}\"", a.replace('"', "\\\""))
        }
    }

    /// Starts the helper as administrator. The consent prompt shows while
    /// this blocks. Returns the helper's process handle.
    fn start_elevated(exe: &std::path::Path, args: &[String]) -> Result<Owned, Failure> {
        use windows_sys::Win32::UI::Shell::*;
        let file = platform::wide(exe);
        let params = platform::wide(args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" "));
        let verb = platform::wide("runas");
        // `ShellExecuteExW` can hand the work to shell extensions, which need
        // COM on the calling thread; its documentation asks for this apartment.
        let _com = platform::ComSta::try_init().ok();
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        // The usual way to start a program as administrator (Chromium's
        // LaunchElevatedProcess does the same), plus NOASYNC: this thread
        // has no message loop and ends soon after.
        info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
        info.hwnd = platform::own_window();
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.nShow = 0; // SW_HIDE: the helper has no window; hide a debug build's console
        unsafe {
            if ShellExecuteExW(&mut info) == 0 {
                return Err(if GetLastError() == ERROR_CANCELLED {
                    Failure::Declined
                } else {
                    Failure::Failed(crate::errors::classify_io_error(
                        &io::Error::last_os_error(),
                        crate::errors::IoContext::ElevatedStart,
                    ))
                });
            }
        }
        if info.hProcess.is_null() {
            return Err(Failure::Failed(crate::errors::UserError::with_next_step(
                "Windows started the administrator helper without saying which process it is.",
                "Sizes marked ≥ are still at least that.",
            )));
        }
        Ok(Owned(info.hProcess))
    }

    fn map_io_err(e: io::Error, cancel: &RetryCancel) -> Failure {
        if cancel.is_cancelled() || e.kind() == io::ErrorKind::Interrupted {
            Failure::Cancelled
        } else if e.kind() == io::ErrorKind::TimedOut {
            Failure::TimedOut
        } else {
            lost(e)
        }
    }

    /// Disconnects and closes the server pipe handle before waiting for the
    /// helper process to exit, so a starting helper cannot still connect to an
    /// open pipe and block in `read_jobs` until the wait times out.
    fn close_server_before_wait(server: Server, wait_for_helper: impl FnOnce()) {
        unsafe {
            DisconnectNamedPipe(server.pipe.0);
        }
        drop(server);
        wait_for_helper();
    }

    pub(super) fn retry_streaming(
        jobs: &[Job],
        elevate: bool,
        cancel: &RetryCancel,
        args: &dyn Fn(&str, u32) -> Vec<String>,
        on_measured: &mut dyn FnMut(usize, Measured),
    ) -> Result<usize, Failure> {
        if cancel.is_cancelled() {
            return Err(Failure::Cancelled);
        }
        let fail = |e: io::Error| {
            Failure::Failed(crate::errors::classify_io_error(
                &e,
                crate::errors::IoContext::ElevatedStart,
            ))
        };
        let exe = std::env::current_exe().map_err(fail)?;
        let name = pipe_name();
        // Created before the helper starts, as the only instance allowed:
        // if another program already holds this name, this fails and nothing
        // is started.
        let server = Server::create(&name).map_err(fail)?;
        let argv = args(&name, std::process::id());
        let mut child = None;
        let helper = if elevate {
            start_elevated(&exe, &argv)?
        } else {
            use std::os::windows::io::AsRawHandle;
            let c = std::process::Command::new(&exe)
                .args(&argv)
                .spawn()
                .map_err(fail)?;
            let h = c.as_raw_handle() as HANDLE;
            child = Some(c);
            // A copy of the handle, so `Owned` and the `Child` each close
            // their own.
            Owned(unsafe {
                let mut dup = std::ptr::null_mut();
                let me = GetCurrentProcess();
                if windows_sys::Win32::Foundation::DuplicateHandle(
                    me,
                    h,
                    me,
                    &mut dup,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                ) == 0
                {
                    return Err(fail(last_error("helper handle")));
                }
                dup
            })
        };
        let result = (|| {
            let expected = unsafe { GetProcessId(helper.0) };
            let client = server
                .accept(helper.0, cancel, IO_TIMEOUT_MS)
                .map_err(|e| map_io_err(e, cancel))?;
            if expected == 0 || client != expected {
                return Err(Failure::Failed(crate::errors::UserError::with_next_step(
                    "A different program connected to the administrator helper, so Mopper sent it nothing.",
                    "Sizes marked ≥ are still at least that.",
                )));
            }
            let mut s = ServerIo {
                server: &server,
                helper: helper.0,
                cancel,
                timeout_ms: IO_TIMEOUT_MS,
            };
            let map_connected_err = |e: io::Error| {
                let failure = map_io_err(e, cancel);
                if matches!(failure, Failure::Cancelled) {
                    let _ = server.write_cancel_byte(helper.0, CANCEL_WRITE_TIMEOUT_MS);
                }
                failure
            };
            write_jobs(&mut s, jobs).map_err(&map_connected_err)?;
            read_result_header(&mut s, jobs.len()).map_err(&map_connected_err)?;
            let mut completed = 0usize;
            for idx in 0..jobs.len() {
                if cancel.is_cancelled() {
                    let _ = server.write_cancel_byte(helper.0, CANCEL_WRITE_TIMEOUT_MS);
                    return Err(Failure::Cancelled);
                }
                let m = read_next_result(&mut s).map_err(&map_connected_err)?;
                on_measured(idx, m);
                completed += 1;
            }
            Ok(completed)
        })();
        close_server_before_wait(server, || unsafe {
            WaitForSingleObject(helper.0, 5_000);
        });
        if let Some(mut c) = child {
            let _ = c.wait();
        }
        result
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn cancel_keeps_pipe_open_for_direct_cancel_byte_before_disconnect() {
            let name = pipe_name();
            let server = Server::create(&name).unwrap();
            let pid = std::process::id();
            let client_name = name.clone();
            let client = std::thread::spawn(move || {
                let mut f = connect(&client_name, pid).unwrap();
                let mut byte = [0u8; 1];
                f.read_exact(&mut byte).unwrap();
                byte[0]
            });

            let cancel = RetryCancel::new();
            // A real handle: `WaitForMultipleObjects` refuses the
            // `GetCurrentProcess` pseudo-handle.
            let self_handle = Owned(unsafe {
                windows_sys::Win32::System::Threading::OpenProcess(
                    windows_sys::Win32::System::Threading::PROCESS_SYNCHRONIZE,
                    0,
                    pid,
                )
            });
            assert!(!self_handle.0.is_null());
            let self_proc = self_handle.0;
            let connected_pid = server.accept(self_proc, &cancel, 5_000).unwrap();
            assert_eq!(connected_pid, pid);

            cancel.cancel();
            let mut s = ServerIo {
                server: &server,
                helper: self_proc,
                cancel: &cancel,
                timeout_ms: 1_000,
            };
            let mut scratch = [0u8; 1];
            let err = s.read(&mut scratch).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Interrupted);

            // Pipe must still be connected so CANCEL_BYTE reaches the helper
            // before DisconnectNamedPipe tears down the channel.
            server.write_cancel_byte(self_proc, 1_000).unwrap();
            let received = client.join().unwrap();
            assert_eq!(received, CANCEL_BYTE);

            unsafe { DisconnectNamedPipe(server.pipe.0) };
        }

        #[test]
        fn close_server_before_wait_prevents_connect_after_accept_cancel() {
            let name = pipe_name();
            let server = Server::create(&name).unwrap();
            let pid = std::process::id();
            let self_handle = Owned(unsafe {
                windows_sys::Win32::System::Threading::OpenProcess(
                    windows_sys::Win32::System::Threading::PROCESS_SYNCHRONIZE,
                    0,
                    pid,
                )
            });
            assert!(!self_handle.0.is_null());

            let cancel = RetryCancel::new();
            cancel.cancel();
            let accept_err = server.accept(self_handle.0, &cancel, 5_000).unwrap_err();
            assert_eq!(accept_err.kind(), io::ErrorKind::Interrupted);

            let mut waited = false;
            close_server_before_wait(server, || {
                waited = true;
                let err = connect(&name, pid).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::NotFound);
            });
            assert!(waited);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn requests_and_answers_survive_the_trip_and_bad_ones_are_refused() {
        let jobs = vec![
            Job {
                path: std::env::temp_dir().join("a folder").join("ünïcode"),
                older_than: 0,
            },
            Job {
                path: std::env::temp_dir().join("b"),
                older_than: 1_700_000_000,
            },
        ];
        let mut buf = Vec::new();
        write_jobs(&mut buf, &jobs).unwrap();
        assert_eq!(read_jobs(&mut buf.as_slice()).unwrap(), jobs);
        let results = vec![
            Measured {
                bytes: u64::MAX,
                files: 3,
                newest: 5,
                unreadable: 6,
                listed: true,
            },
            Measured::default(),
        ];
        let mut out = Vec::new();
        write_results(&mut out, &results).unwrap();
        assert_eq!(RESULT_LEN, 29);
        assert_eq!(out.len(), 12 + results.len() * (1 + RESULT_LEN));
        assert_eq!(read_results(&mut out.as_slice(), 2).unwrap(), results);
        // Malformed: wrong count, cut short, wrong header, relative path,
        // absurd sizes.
        assert!(read_results(&mut out.as_slice(), 3).is_err());
        assert!(read_results(&mut &out[..out.len() - 1], 2).is_err());
        for old_magic in [b"MOPRTRY1", b"MOPRTRY2"] {
            let mut old_hdr = out.clone();
            old_hdr[..8].copy_from_slice(old_magic);
            assert!(read_results(&mut old_hdr.as_slice(), 2).is_err());
            let mut old_jobs = buf.clone();
            old_jobs[..8].copy_from_slice(old_magic);
            assert!(read_jobs(&mut old_jobs.as_slice()).is_err());
        }
        let mut odd = out.clone();
        *odd.last_mut().unwrap() = 2;
        assert!(
            read_results(&mut odd.as_slice(), 2).is_err(),
            "a flag is 0 or 1"
        );
        assert!(read_jobs(&mut &buf[1..]).is_err());
        let mut rel = Vec::new();
        write_jobs(
            &mut rel,
            &[Job {
                path: PathBuf::from("relative"),
                older_than: 0,
            }],
        )
        .unwrap();
        assert!(read_jobs(&mut rel.as_slice()).is_err());
        let mut many = MAGIC.to_vec();
        many.extend_from_slice(&(MAX_JOBS as u32 + 1).to_le_bytes());
        assert!(read_jobs(&mut many.as_slice()).is_err());
        let mut long = MAGIC.to_vec();
        long.extend_from_slice(&1u32.to_le_bytes());
        long.extend_from_slice(&0u64.to_le_bytes());
        long.extend_from_slice(&(MAX_PATH_UNITS as u32 + 1).to_le_bytes());
        assert!(read_jobs(&mut long.as_slice()).is_err());
    }

    #[test]
    fn read_jobs_accepts_local_paths_and_rejects_unc_device_and_relative_paths() {
        let roundtrip = |p: PathBuf| {
            let mut buf = Vec::new();
            write_jobs(
                &mut buf,
                &[Job {
                    path: p,
                    older_than: 0,
                }],
            )
            .unwrap();
            read_jobs(&mut buf.as_slice())
        };

        for kind in [0, 1, 4, 99] {
            assert!(!local_drive_kind(kind));
        }
        assert!(local_drive_kind(3));
        // Local paths are accepted.
        assert!(roundtrip(std::env::temp_dir().join("mopper-local-ok")).is_ok());
        #[cfg(windows)]
        {
            for ok in [
                r"C:\",
                r"C:\Windows\System32",
                r"\\?\C:\",
                r"\\?\C:\Windows\System32",
            ] {
                assert!(
                    roundtrip(PathBuf::from(ok)).is_ok(),
                    "expected local path to be accepted: {ok}"
                );
            }
        }

        // UNC, verbatim UNC, device namespace, relative, and parent-traversal paths are rejected.
        for bad in [
            r"\\server\share\dir",
            r"\\?\UNC\server\share\dir",
            r"\\.\PhysicalDrive0",
            r"\\.\pipe\mopper-retry-1",
            r"\\.\C:\Windows",
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\dir",
            r"C:relative",
            r"\Windows",
            "relative",
            r"relative\sub",
        ] {
            assert!(
                roundtrip(PathBuf::from(bad)).is_err(),
                "expected non-local path to be rejected: {bad}"
            );
        }

        assert!(roundtrip(std::env::temp_dir().join("a").join("..").join("b")).is_err());
        #[cfg(windows)]
        {
            for bad in [r"C:\Windows\..\System32", r"\\?\C:\Windows\..\System32"] {
                assert!(
                    roundtrip(PathBuf::from(bad)).is_err(),
                    "expected traversal path to be rejected: {bad}"
                );
            }
        }
    }

    #[test]
    fn only_mopper_pipe_names_are_accepted() {
        assert!(valid_pipe_name(r"\\.\pipe\mopper-retry-123-00ff"));
        for bad in [
            r"\\.\pipe\mopper-retry-",
            r"\\.\pipe\other",
            r"C:\Windows\win.ini",
            r"\\.\pipe\mopper-retry-a\..\x",
            r"\\server\pipe\mopper-retry-1",
        ] {
            assert!(!valid_pipe_name(bad), "{bad}");
        }
    }

    #[test]
    fn measures_like_the_scan_and_counts_what_it_cant_list() {
        let base = std::env::temp_dir().join(format!("mopper-elev-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("a").join("b")).unwrap();
        fs::write(base.join("a").join("one.bin"), vec![1u8; 300]).unwrap();
        fs::write(base.join("a").join("b").join("two.bin"), vec![1u8; 700]).unwrap();
        let m = measure(&[
            Job {
                path: base.join("a"),
                older_than: 0,
            },
            Job {
                path: base.join("missing"),
                older_than: 0,
            },
        ]);
        eprintln!("ELEVATED MEASURE: {m:?}");
        assert_eq!(
            (m[0].bytes, m[0].files, m[0].unreadable, m[0].listed),
            (1000, 2, 0, true)
        );
        assert_eq!((m[1].bytes, m[1].unreadable, m[1].listed), (0, 1, false));
        fs::remove_dir_all(&base).unwrap();
    }

    /// Run by `measures_through_the_pipe_*` as a separate process: the test
    /// binary is the helper. Does nothing when run any other way.
    #[test]
    #[ignore]
    fn zz_retry_helper() {
        let args: Vec<String> = std::env::args().collect();
        let get = |k: &str| {
            args.iter()
                .find_map(|a| a.strip_prefix(k))
                .map(str::to_string)
        };
        if let (Some(pipe), Some(pid)) = (get("pipe="), get("pid=")) {
            std::process::exit(helper_main(&[pipe, pid]));
        }
    }

    #[cfg(windows)]
    fn helper_args(pipe: &str, pid: u32) -> Vec<String> {
        vec![
            "--exact".into(),
            "elevated::tests::zz_retry_helper".into(),
            "--ignored".into(),
            format!("pipe={pipe}"),
            format!("pid={pid}"),
        ]
    }

    /// The whole path except the prompt: Mopper makes the pipe, starts the
    /// helper (the test binary, as a normal child), both check each other,
    /// and the sizes come back.
    #[cfg(windows)]
    #[test]
    fn measures_through_the_pipe_with_a_helper_process() {
        let base = std::env::temp_dir().join(format!("mopper-elev-pipe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("x")).unwrap();
        fs::write(base.join("x").join("f.bin"), vec![1u8; 4321]).unwrap();
        let jobs = vec![
            Job {
                path: base.join("x"),
                older_than: 0,
            },
            Job {
                path: base.join("gone"),
                older_than: 0,
            },
        ];
        let r = retry_with(&jobs, false, helper_args);
        eprintln!("RETRY PIPE: {r:?}");
        let r = r.unwrap();
        assert_eq!(
            (r[0].bytes, r[0].files, r[0].unreadable, r[0].listed),
            (4321, 1, 0, true)
        );
        assert_eq!((r[1].unreadable, r[1].listed), (1, false));
        // A helper told the wrong parent refuses to connect, so Mopper gets
        // no answer and says so.
        let wrong = retry_with(&jobs, false, |pipe, pid| helper_args(pipe, pid + 1));
        eprintln!("RETRY WRONG PARENT: {wrong:?}");
        // How it reads depends on when the helper lets go of the pipe; any
        // failure is right, an answer is not.
        assert!(matches!(wrong, Err(Failure::Failed(_))));
        fs::remove_dir_all(&base).unwrap();
    }

    /// The real prompt path (`runas`). Only where it can't show a prompt
    /// nobody would answer: when the tests already run as administrator,
    /// as on CI, Windows starts the helper without asking.
    #[cfg(windows)]
    #[test]
    fn measures_through_the_real_runas_path_when_already_administrator() {
        let elevated = crate::platform::is_elevated();
        eprintln!("RETRY RUNAS: tests run as administrator: {elevated}");
        if !elevated {
            return;
        }
        let base = std::env::temp_dir().join(format!("mopper-elev-runas-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("f.bin"), vec![1u8; 999]).unwrap();
        let r = retry_with(
            &[Job {
                path: base.clone(),
                older_than: 0,
            }],
            true,
            helper_args,
        );
        eprintln!("RETRY RUNAS: {r:?}");
        assert_eq!(r.unwrap()[0].bytes, 999);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn streaming_framing_and_cooperative_cancel_stop_between_folders() {
        // 1. Streaming framing round-trip.
        let sample = vec![
            Measured {
                bytes: 1234,
                files: 5,
                newest: 890,
                unreadable: 0,
                listed: true,
            },
            Measured {
                bytes: 0,
                files: 0,
                newest: 0,
                unreadable: 1,
                listed: false,
            },
        ];
        let mut buf = Vec::new();
        write_result_header(&mut buf, sample.len()).unwrap();
        for m in &sample {
            write_one_result(&mut buf, m).unwrap();
        }
        let mut cursor = buf.as_slice();
        read_result_header(&mut cursor, sample.len()).unwrap();
        let mut back = Vec::new();
        for _ in 0..sample.len() {
            back.push(read_next_result(&mut cursor).unwrap());
        }
        assert_eq!(back, sample);

        // Cancel byte framing.
        let mut cbuf = Vec::new();
        write_cancel(&mut cbuf).unwrap();
        assert_eq!(cbuf, vec![CANCEL_BYTE]);

        // 2. Cooperative cancel stops measure_streaming between folders without emitting unstarted ones.
        let base = std::env::temp_dir().join(format!("mopper-elev-cancel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for d in ["one", "two", "three"] {
            fs::create_dir_all(base.join(d)).unwrap();
            fs::write(base.join(d).join("f.bin"), vec![1u8; 250]).unwrap();
        }
        let jobs = vec![
            Job {
                path: base.join("one"),
                older_than: 0,
            },
            Job {
                path: base.join("two"),
                older_than: 0,
            },
            Job {
                path: base.join("three"),
                older_than: 0,
            },
        ];
        let cancel = AtomicBool::new(false);
        let counters = Counters::default();
        let mut got = Vec::new();
        let count = measure_streaming(&jobs, &cancel, &counters, |idx, m| {
            got.push((idx, m));
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 1);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, 0);
        assert_eq!(got[0].1.bytes, 250);
        assert!(cancel.load(std::sync::atomic::Ordering::Relaxed));
        let _ = fs::remove_dir_all(&base);
    }

    fn link_dir(link: &std::path::Path, target: &std::path::Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        {
            let out = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "mklink /J failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[test]
    fn measure_streaming_refuses_symlink_root_and_symlink_ancestor() {
        let fixture = std::env::temp_dir().join(format!("mopper-elev-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&fixture);
        let target_root = fixture.join("target_root");
        let target_ancestor = fixture.join("target_ancestor");
        let real_dir = fixture.join("real_dir");
        fs::create_dir_all(&target_root).unwrap();
        fs::create_dir_all(target_ancestor.join("nested")).unwrap();
        fs::create_dir_all(&real_dir).unwrap();
        fs::write(target_root.join("a.bin"), vec![1u8; 100]).unwrap();
        fs::write(target_root.join("b.bin"), vec![2u8; 146]).unwrap();
        fs::write(
            target_ancestor.join("nested").join("secret.bin"),
            vec![3u8; 123],
        )
        .unwrap();
        fs::write(real_dir.join("ok.bin"), vec![4u8; 50]).unwrap();

        link_dir(&fixture.join("link_root"), &target_root);
        link_dir(&fixture.join("link_ancestor"), &target_ancestor);

        let jobs = vec![
            Job {
                path: fixture.join("link_root"),
                older_than: 0,
            },
            Job {
                path: fixture.join("link_ancestor").join("nested"),
                older_than: 0,
            },
            Job {
                path: real_dir.clone(),
                older_than: 0,
            },
        ];
        let cancel = AtomicBool::new(false);
        let counters = Counters::default();
        let mut results = Vec::new();
        let count = measure_streaming(&jobs, &cancel, &counters, |idx, m| {
            results.push((idx, m));
            Ok(())
        })
        .unwrap();

        assert_eq!(count, 3);
        assert_eq!(results.len(), 3);
        assert_eq!(
            results[0],
            (
                0,
                Measured {
                    bytes: 0,
                    files: 0,
                    newest: 0,
                    unreadable: 1,
                    listed: false,
                }
            )
        );
        assert_eq!(
            results[1],
            (
                1,
                Measured {
                    bytes: 0,
                    files: 0,
                    newest: 0,
                    unreadable: 1,
                    listed: false,
                }
            )
        );
        assert_eq!(results[2].0, 2);
        assert_eq!(
            (
                results[2].1.bytes,
                results[2].1.files,
                results[2].1.unreadable,
                results[2].1.listed
            ),
            (50, 1, 0, true)
        );
        let _ = fs::remove_dir_all(&fixture);
    }

    #[test]
    fn read_next_result_skips_interleaved_heartbeats_and_rejects_unknown_frame_tags() {
        let first = Measured {
            bytes: 4096,
            files: 7,
            newest: 1_700_000_000,
            unreadable: 1,
            listed: true,
        };
        let second = Measured {
            bytes: 0,
            files: 0,
            newest: 0,
            unreadable: 2,
            listed: false,
        };

        let mut stream = Vec::new();
        write_result_header(&mut stream, 2).unwrap();
        write_heartbeat(&mut stream).unwrap();
        write_heartbeat(&mut stream).unwrap();
        write_one_result(&mut stream, &first).unwrap();
        write_heartbeat(&mut stream).unwrap();
        write_one_result(&mut stream, &second).unwrap();

        let mut cursor = stream.as_slice();
        read_result_header(&mut cursor, 2).unwrap();
        assert_eq!(read_next_result(&mut cursor).unwrap(), first);
        assert_eq!(read_next_result(&mut cursor).unwrap(), second);

        for invalid_tag in [0x00u8, 0x03, 0xFF] {
            let bad_stream = [invalid_tag];
            let err = read_next_result(&mut bad_stream.as_slice()).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert!(
                err.to_string().contains("answer frame"),
                "unexpected error for tag {invalid_tag:#x}: {err}"
            );
        }
    }

    #[test]
    fn heartbeat_thread_emits_only_when_counters_advance_and_stops_promptly() {
        let out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let counters = Arc::new(Counters::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let stop = Arc::new((Mutex::new(false), Condvar::new()));

        let hb = spawn_heartbeat_thread(
            out.clone(),
            counters.clone(),
            cancel.clone(),
            done.clone(),
            stop.clone(),
            std::time::Duration::from_millis(20),
        )
        .expect("heartbeat thread should spawn");

        // No counter progress -> no heartbeats (stalled helper still times out).
        std::thread::sleep(std::time::Duration::from_millis(70));
        assert!(out.lock().unwrap().is_empty());

        // Advancing counters produces at least one FRAME_HEARTBEAT.
        counters.dirs.fetch_add(1, Relaxed);
        counters.files.fetch_add(3, Relaxed);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while out.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let after_first = {
            let guard = out.lock().unwrap();
            assert!(
                !guard.is_empty(),
                "expected heartbeat after counter progress"
            );
            assert!(guard.iter().all(|&b| b == FRAME_HEARTBEAT));
            guard.len()
        };

        // Once progress stops again, no further heartbeats are emitted.
        std::thread::sleep(std::time::Duration::from_millis(70));
        assert_eq!(out.lock().unwrap().len(), after_first);

        // Interleaving a result under the same mutex still decodes cleanly.
        let sample = Measured {
            bytes: 512,
            files: 2,
            newest: 123,
            unreadable: 0,
            listed: true,
        };
        {
            let mut w = out.lock().unwrap();
            write_one_result(&mut *w, &sample).unwrap();
        }

        // Stop wakes the heartbeat thread immediately.
        done.store(true, Relaxed);
        {
            let mut stopped = stop.0.lock().unwrap();
            *stopped = true;
            stop.1.notify_all();
        }
        hb.join().unwrap();

        let bytes = out.lock().unwrap().clone();
        assert_eq!(read_next_result(&mut bytes.as_slice()).unwrap(), sample);
    }

    #[test]
    fn measure_streaming_updates_shared_counters_during_walk() {
        let base =
            std::env::temp_dir().join(format!("mopper-elev-counters-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("sub")).unwrap();
        fs::write(base.join("a.bin"), vec![1u8; 64]).unwrap();
        fs::write(base.join("sub").join("b.bin"), vec![2u8; 128]).unwrap();

        let jobs = vec![Job {
            path: base.clone(),
            older_than: 0,
        }];
        let cancel = AtomicBool::new(false);
        let counters = Counters::default();
        let mut results = Vec::new();
        let count = measure_streaming(&jobs, &cancel, &counters, |idx, m| {
            results.push((idx, m));
            Ok(())
        })
        .unwrap();

        assert_eq!(count, 1);
        assert_eq!(results[0].1.bytes, 192);
        assert_eq!(results[0].1.files, 2);
        assert!(counters.dirs.load(Relaxed) >= 2);
        assert_eq!(counters.files.load(Relaxed), 2);
        assert!(counter_progress(&counters) >= 4);
        let _ = fs::remove_dir_all(&base);
    }
}
