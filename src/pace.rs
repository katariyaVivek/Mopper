//! How hard the scan pushes (decision 23B).
//!
//! The scan runs at normal priority while the PC is otherwise idle, and drops
//! to Windows background mode while the user is typing or clicking, or while
//! other programs write heavily. Writes are summed per program, leaving out
//! Mopper and Windows' own System process: a directory scan makes Windows
//! write metadata on its own (seen on the owner's PC: 4,000+ writes/s with no
//! program to blame), and counting that made the scan slow itself down. Memory priority stays low throughout
//! so the scan doesn't push the user's apps out of RAM.
//!
//! Scanning threads call [`obey`] before listing each folder: one relaxed
//! atomic load, and a system call only when the mode changes.

use crate::platform;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Why the scan is running the way it is right now.
pub const FAST: u8 = 0;
pub const INPUT: u8 = 1;
pub const DISK: u8 = 2;
/// Forced background mode (`MOPPER_PRIORITY=background`, tests only).
pub const FORCED: u8 = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Adaptive,
    Background,
    Normal,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Adaptive => "adaptive",
            Mode::Background => "background",
            Mode::Normal => "normal",
        }
    }
}

/// Input within this long counts as "the user is using the PC".
const INPUT_HOLD_MS: u64 = 2_000;
/// Writes above this, summed over other programs, count as "another app is busy".
const DISK_HOT_BYTES: f64 = 20.0 * 1024.0 * 1024.0;
/// The disk must stay quiet this many ticks before the scan speeds up again.
const DISK_COOL_TICKS: u32 = 8;
const TICK: Duration = Duration::from_millis(250);

static STATE: AtomicU8 = AtomicU8::new(FAST);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static EXTRA_ACTIVE: AtomicU32 = AtomicU32::new(0);

/// Time spent in each state while scanning, for the report.
pub struct Stats {
    pub fast_ms: AtomicU64,
    pub input_ms: AtomicU64,
    pub disk_ms: AtomicU64,
    pub forced_ms: AtomicU64,
    pub switches: AtomicU64,
    /// Highest other-program write rate seen, bytes/s.
    pub writes_peak: AtomicU64,
    pub writes_known: AtomicBool,
}

pub static STATS: Stats = Stats {
    fast_ms: AtomicU64::new(0),
    input_ms: AtomicU64::new(0),
    disk_ms: AtomicU64::new(0),
    forced_ms: AtomicU64::new(0),
    switches: AtomicU64::new(0),
    writes_peak: AtomicU64::new(0),
    writes_known: AtomicBool::new(false),
};

thread_local! {
    static IN_BACKGROUND: Cell<bool> = const { Cell::new(false) };
}

/// Current reason (FAST, INPUT, DISK or FORCED).
pub fn reason() -> u8 {
    STATE.load(Relaxed)
}

/// Called by scanning threads before each folder.
pub fn obey() {
    let want = STATE.load(Relaxed) != FAST;
    IN_BACKGROUND.with(|c| {
        if c.get() != want {
            platform::set_background(want);
            c.set(want);
        }
    });
}

/// Called once on every scanning thread when it starts.
pub fn init_thread() {
    platform::low_memory_priority();
}

static MONITOR: std::sync::OnceLock<std::thread::Thread> = std::sync::OnceLock::new();

pub(crate) fn monitor_active() -> bool {
    ACTIVE.load(Relaxed) || EXTRA_ACTIVE.load(Relaxed) > 0
}

/// Marks whether a scan is running; the monitor sleeps while none is.
pub fn set_active(on: bool) {
    ACTIVE.store(on, Relaxed);
    if let Some(t) = MONITOR.get() {
        t.unpark();
    }
}

/// RAII guard keeping the pace monitor awake for on-demand background walks
/// without clobbering `scanner.rs`'s `set_active(bool)` state.
pub struct ActiveGuard(&'static AtomicU32);

impl ActiveGuard {
    fn enter(count: &'static AtomicU32) -> Self {
        count.fetch_add(1, Relaxed);
        Self(count)
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

pub fn enter_active() -> ActiveGuard {
    let guard = ActiveGuard::enter(&EXTRA_ACTIVE);
    if let Some(t) = MONITOR.get() {
        t.unpark();
    }
    guard
}

/// Hysteresis for the disk signal.
#[derive(Default)]
pub struct DiskHot {
    hot: bool,
    cool_ticks: u32,
}

/// Pure decision, unit-tested. `idle_ms`/`disk_write` are None when unknown
/// (treated as idle / quiet).
pub fn decide(mode: Mode, idle_ms: Option<u64>, disk_write: Option<f64>, d: &mut DiskHot) -> u8 {
    match mode {
        Mode::Normal => return FAST,
        Mode::Background => return FORCED,
        Mode::Adaptive => {}
    }
    match disk_write {
        Some(b) if b > DISK_HOT_BYTES => {
            d.hot = true;
            d.cool_ticks = 0;
        }
        _ if d.hot => {
            d.cool_ticks += 1;
            if d.cool_ticks >= DISK_COOL_TICKS {
                d.hot = false;
            }
        }
        _ => {}
    }
    if idle_ms.is_some_and(|ms| ms < INPUT_HOLD_MS) {
        INPUT
    } else if d.hot {
        DISK
    } else {
        FAST
    }
}

/// Starts the monitor thread, once per process: a second scanner thread
/// (tests) uses the same one. It sleeps (parked) while no scan is running.
pub fn start_monitor(mode: Mode) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| spawn_monitor(mode));
}

fn spawn_monitor(mode: Mode) {
    STATE.store(decide(mode, None, None, &mut DiskHot::default()), Relaxed);
    let spawned = std::thread::Builder::new()
        .name("mopper-pace".into())
        .spawn(move || {
            let mut disk = platform::OtherWrites::open();
            let mut hot = DiskHot::default();
            loop {
                while !monitor_active() {
                    std::thread::park();
                }
                let mut last = Instant::now();
                while monitor_active() {
                    std::thread::park_timeout(TICK);
                    let writes = disk.as_mut().and_then(|d| d.bytes_per_sec());
                    if let Some(w) = writes {
                        STATS.writes_known.store(true, Relaxed);
                        STATS.writes_peak.fetch_max(w as u64, Relaxed);
                    }
                    let now = decide(mode, platform::input_idle_ms(), writes, &mut hot);
                    let ms = last.elapsed().as_millis() as u64;
                    last = Instant::now();
                    let prev = STATE.swap(now, Relaxed);
                    if prev != now {
                        STATS.switches.fetch_add(1, Relaxed);
                    }
                    let bucket = match prev {
                        INPUT => &STATS.input_ms,
                        DISK => &STATS.disk_ms,
                        FORCED => &STATS.forced_ms,
                        _ => &STATS.fast_ms,
                    };
                    bucket.fetch_add(ms, Relaxed);
                }
            }
        });
    if let Ok(h) = spawned {
        let _ = MONITOR.set(h.thread().clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decides() {
        let mut d = DiskHot::default();
        assert_eq!(decide(Mode::Normal, Some(0), Some(1e9), &mut d), FAST);
        assert_eq!(decide(Mode::Background, None, None, &mut d), FORCED);
        // Idle PC, quiet disk: full speed.
        assert_eq!(
            decide(Mode::Adaptive, Some(60_000), Some(0.0), &mut d),
            FAST
        );
        assert_eq!(decide(Mode::Adaptive, None, None, &mut d), FAST);
        // The user typed a moment ago.
        assert_eq!(decide(Mode::Adaptive, Some(300), Some(0.0), &mut d), INPUT);
        // Another app writes 50 MB/s; the scan stays slow until 8 quiet ticks pass.
        assert_eq!(
            decide(Mode::Adaptive, Some(60_000), Some(50e6), &mut d),
            DISK
        );
        for _ in 0..7 {
            assert_eq!(
                decide(Mode::Adaptive, Some(60_000), Some(0.0), &mut d),
                DISK
            );
        }
        assert_eq!(
            decide(Mode::Adaptive, Some(60_000), Some(0.0), &mut d),
            FAST
        );
    }

    #[test]
    fn nested_guards_stay_counted_until_all_drop() {
        // Its own count: other tests run walks that hold `EXTRA_ACTIVE` meanwhile.
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let first = ActiveGuard::enter(&COUNT);
        let second = ActiveGuard::enter(&COUNT);
        assert_eq!(COUNT.load(Relaxed), 2);
        drop(first);
        assert_eq!(COUNT.load(Relaxed), 1);
        drop(second);
        assert_eq!(COUNT.load(Relaxed), 0);
    }
}
