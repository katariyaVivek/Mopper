//! Runs the scan on a background thread and streams results to the UI.
//!
//! Phase order is chosen for time-to-first-result (decision 6A): small targeted
//! cache walks first, then leftovers, then the full drive walk (C: first,
//! other internal drives next, removable/network only on request — 7A).

use crate::leftovers::{self, owner, personal_label, squash};
use crate::model::*;
use crate::pace;
use crate::platform::{self, is_within, KnownDirs};
use crate::rules::{self, RULES};
use crate::walk::{list_dir, Counters, Walker};
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MB: u64 = 1024 * 1024;

pub enum Command {
    ScanDrive(usize),
}

/// Live progress of the drive walk, read by the UI every frame.
#[derive(Default)]
pub struct Progress {
    pub counters: Counters,
    /// Drive index being walked, or usize::MAX.
    pub drive: AtomicUsize,
}

pub struct Scan {
    pub events: Receiver<ScanEvent>,
    pub commands: Sender<Command>,
    pub cancel: Arc<AtomicBool>,
    pub progress: Arc<Progress>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        // Closing Mopper stops the scan (decision 5A).
        self.cancel.store(true, Relaxed);
    }
}

type Repaint = Arc<dyn Fn() + Send + Sync>;

struct Ctx {
    tx: Mutex<Sender<ScanEvent>>,
    repaint: Repaint,
    cancel: Arc<AtomicBool>,
    progress: Arc<Progress>,
    dirs: KnownDirs,
}

impl Ctx {
    fn send(&self, e: ScanEvent) {
        let _ = self.tx.lock().unwrap().send(e);
        (self.repaint)();
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Relaxed)
    }
}

pub fn start(repaint: Repaint) -> Scan {
    let (tx, events) = channel();
    let (commands, cmd_rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let progress = Arc::new(Progress { drive: AtomicUsize::new(usize::MAX), ..Default::default() });
    let cx = Ctx {
        tx: Mutex::new(tx),
        repaint,
        cancel: cancel.clone(),
        progress: progress.clone(),
        dirs: KnownDirs::from_env(),
    };
    std::thread::Builder::new()
        .name("mopper-scan".into())
        .spawn(move || run(cx, cmd_rx))
        .expect("spawn scanner");
    Scan { events, commands, cancel, progress }
}

/// Scan settings. Defaults are the product's; the `MOPPER_*` variables exist
/// only so performance tests can compare settings (docs/performance.md).
pub struct Tuning {
    pub threads: usize,
    pub mode: pace::Mode,
    /// Drive letters to walk, e.g. ["C"]; empty = all internal drives.
    pub drives: Vec<String>,
}

impl Tuning {
    pub fn from_env() -> Self {
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        let threads = std::env::var("MOPPER_THREADS").ok().and_then(|v| v.parse().ok()).filter(|&n: &usize| (1..=64).contains(&n));
        let mode = match std::env::var("MOPPER_PRIORITY").unwrap_or_default().to_lowercase().as_str() {
            "normal" => pace::Mode::Normal,
            "background" => pace::Mode::Background,
            _ => pace::Mode::Adaptive,
        };
        let drives = std::env::var("MOPPER_DRIVES")
            .map(|v| v.split(',').map(|d| d.trim().trim_end_matches([':', '\\']).to_uppercase()).filter(|d| !d.is_empty()).collect())
            .unwrap_or_default();
        Tuning { threads: threads.unwrap_or((cores / 2).clamp(2, 6)), mode, drives }
    }
    fn wants(&self, d: &Drive) -> bool {
        if self.drives.is_empty() {
            return true;
        }
        let root = d.root.display().to_string().to_uppercase();
        self.drives.iter().any(|l| root.trim_end_matches(['\\', '/', ':']) == l)
    }
}

fn run(cx: Ctx, commands: Receiver<Command>) {
    let tune = Tuning::from_env();
    pace::init_thread();
    pace::start_monitor(tune.mode);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(tune.threads)
        .thread_name(|i| format!("mopper-walk-{i}"))
        .start_handler(|_| pace::init_thread())
        .build()
        .expect("thread pool");

    let drives = platform::drives();
    cx.send(ScanEvent::Drives(drives.clone()));

    pace::set_active(true);
    pool.install(|| {
        cx.send(ScanEvent::Phase("Looking for caches and temporary files".into()));
        let claimed = caches(&cx);
        if cx.cancelled() {
            return;
        }
        cx.send(ScanEvent::Phase("Comparing app folders with installed programs".into()));
        app_leftovers(&cx, &claimed);
        for (i, d) in drives.iter().enumerate() {
            if d.kind == DriveKind::Internal && tune.wants(d) && !cx.cancelled() {
                walk_drive(&cx, i, d);
            }
        }
        pace::set_active(false);
        cx.send(ScanEvent::Done);
    });
    // Removable and network drives are scanned only when asked (decision 7A).
    loop {
        if cx.cancelled() {
            break;
        }
        match commands.recv_timeout(Duration::from_millis(250)) {
            Ok(Command::ScanDrive(i)) => {
                if let Some(d) = drives.get(i) {
                    pace::set_active(true);
                    pool.install(|| walk_drive(&cx, i, d));
                    pace::set_active(false);
                    cx.send(ScanEvent::Done);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

struct Sized {
    bytes: u64,
    files: u64,
    newest: u64,
    inside: Vec<(String, u64)>,
}

/// How a cache rule measures its folders.
#[derive(Clone, Copy)]
struct Measure {
    preselect: bool,
    rebuilt: bool,
    min_age_days: u32,
    only_files: &'static [&'static str],
}

const WHOLE_FOLDER: Measure = Measure { preselect: true, rebuilt: true, min_age_days: 0, only_files: &[] };

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Count only the named files directly inside each folder (e.g. Explorer's
/// thumbcache_*.db), never the rest of the folder.
fn size_files(paths: &[PathBuf], prefixes: &[&str]) -> Sized {
    let mut s = Sized { bytes: 0, files: 0, newest: 0, inside: Vec::new() };
    for p in paths {
        let _ = list_dir(p, &mut |e| {
            let lower = e.name.to_lowercase();
            if !e.is_dir && lower.ends_with(".db") && prefixes.iter().any(|x| lower.starts_with(x)) {
                s.bytes += e.size;
                s.files += 1;
                s.newest = s.newest.max(e.mtime);
                s.inside.push((e.name, e.size));
            }
        });
    }
    s.inside.sort_by(|a, b| b.1.cmp(&a.1));
    s.inside.truncate(6);
    s
}

/// Size a set of folders in parallel and summarise what's inside.
fn size_paths(cx: &Ctx, paths: &[PathBuf], m: Measure) -> Sized {
    if !m.only_files.is_empty() {
        return size_files(paths, m.only_files);
    }
    let scratch = Counters::default();
    let older_than = if m.min_age_days == 0 { 0 } else { now_unix().saturating_sub(m.min_age_days as u64 * 86_400) };
    let w = Walker { cancel: &cx.cancel, counters: &scratch, keep_min: MB, older_than };
    let nodes: Vec<DirNode> = paths.par_iter().map(|p| w.walk(p, short_label(p))).collect();
    let mut inside: Vec<(String, u64)> = if nodes.len() == 1 {
        let n = &nodes[0];
        let mut v: Vec<_> = n.children.iter().map(|c| (c.name.clone(), c.bytes)).collect();
        if n.other_bytes > 0 {
            v.push(("Files and small folders".into(), n.other_bytes));
        }
        v
    } else {
        nodes.iter().map(|n| (n.name.clone(), n.bytes)).collect()
    };
    inside.sort_by(|a, b| b.1.cmp(&a.1));
    Sized {
        bytes: nodes.iter().map(|n| n.bytes).sum(),
        files: nodes.iter().map(|n| n.files).sum(),
        newest: nodes.iter().map(|n| n.newest).max().unwrap_or(0),
        inside,
    }
}

/// "Default › Cache" — enough of the path to tell sibling folders apart.
fn short_label(p: &Path) -> String {
    let c = platform::comps(p);
    let n = c.len();
    if n >= 2 { format!("{} › {}", c[n - 2], c[n - 1]) } else { c.join("") }
}

fn caches(cx: &Ctx) -> Vec<(PathBuf, u64)> {
    let mut claimed: Vec<(PathBuf, u64)> = Vec::new();
    let emit = |cx: &Ctx, claimed: &mut Vec<(PathBuf, u64)>, title: String, app: String, paths: Vec<PathBuf>, consequence: String, evidence: Vec<String>, m: Measure| {
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .filter(|p| !claimed.iter().any(|(c, _)| is_within(p, c) || is_within(c, p)))
            .collect();
        if paths.is_empty() || cx.cancelled() {
            return;
        }
        let s = size_paths(cx, &paths, m);
        // Record each path with its own share so leftovers can subtract it.
        for p in &paths {
            let b = if paths.len() == 1 { s.bytes } else { s.inside.iter().find(|(n, _)| *n == short_label(p)).map(|x| x.1).unwrap_or(0) };
            claimed.push((p.clone(), b));
        }
        if s.bytes < MB {
            return;
        }
        cx.send(ScanEvent::Finding(Finding {
            group: Group::CachesTemp,
            title,
            app,
            paths,
            bytes: s.bytes,
            files: s.files,
            newest: s.newest,
            confidence: Confidence::Verified,
            action: Action::DeleteNow,
            consequence,
            evidence,
            personal: vec![],
            inside: s.inside,
            preselect: m.preselect,
            rebuilt: m.rebuilt,
        }));
    };

    for r in RULES {
        let paths: Vec<PathBuf> = r.patterns.iter().flat_map(|p| rules::expand(p, &cx.dirs)).collect();
        let m = Measure { preselect: r.preselect, rebuilt: r.rebuilt, min_age_days: r.min_age_days, only_files: r.only_files };
        emit(cx, &mut claimed, r.title.into(), r.app.into(), paths, r.consequence.into(), vec![r.evidence.into()], m);
    }
    for c in rules::find_chromium_caches(&cx.dirs) {
        let names: Vec<String> = {
            let mut v: Vec<String> = c.dirs.iter().filter_map(|d| platform::comps(d).last().cloned()).collect();
            v.sort();
            v.dedup();
            v
        };
        let consequence = format!(
            "{} rebuilds these caches as you use it. Pages and screens may load a little slower at first. You stay signed in — sign-ins, bookmarks and settings live in other folders that Mopper leaves alone.",
            c.app
        );
        let evidence = vec![
            format!("Found {} cache folder{} ({}) arranged the way Chromium-based apps — browsers and apps built on Electron — store data they can rebuild.",
                c.dirs.len(), if c.dirs.len() == 1 { "" } else { "s" }, names.join(", ")),
            "Chromium recreates these folders automatically when they are missing.".into(),
        ];
        emit(cx, &mut claimed, format!("{} cache", c.app), c.app, c.dirs, consequence, evidence, WHOLE_FOLDER);
    }
    claimed
}

fn app_leftovers(cx: &Ctx, claimed: &[(PathBuf, u64)]) {
    let apps = platform::installed_apps();
    cx.send(ScanEvent::InstalledApps(apps.clone()));
    let candidates: Vec<_> = leftovers::candidates(&cx.dirs)
        .into_iter()
        .filter(|c| squash(&c.name).len() >= 3 && owner(&c.path, &c.name, &apps).is_none())
        .collect();
    let program_dirs = [&cx.dirs.program_files, &cx.dirs.program_files_x86, &cx.dirs.local_appdata.as_ref().map(|l| l.join("Programs"))];

    candidates.par_iter().for_each(|c| {
        if cx.cancelled() {
            return;
        }
        let scratch = Counters::default();
        let w = Walker { cancel: &cx.cancel, counters: &scratch, keep_min: 0, older_than: 0 };
        let tree = w.walk(&c.path, c.name.clone());
        let in_caches: u64 = claimed.iter().filter(|(p, _)| is_within(p, &c.path)).map(|x| x.1).sum();
        let bytes = tree.bytes.saturating_sub(in_caches);
        if bytes < MB {
            return;
        }
        let mut personal = Vec::new();
        find_personal(&tree, &c.path, 0, &mut personal);

        let mut evidence = vec![
            format!("No app in Windows' list of {} installed programs matches “{}”.", apps.len(), c.name),
            format!("Found in {}.", c.place),
        ];
        if in_caches > 0 {
            evidence.push(format!("{} of cache inside it is listed under Caches & temporary files instead.", fmt_bytes(in_caches)));
        }
        let is_program = program_dirs.iter().any(|p| p.as_ref().is_some_and(|p| is_within(&c.path, p)));
        let consequence = if is_program {
            "If this app is really gone, nothing needs this folder. If it's a portable app or was installed without a setup program, it will stop working. Mopper would send it to the Recycle Bin, so you can restore it."
        } else {
            "If the app is gone for good, nothing will miss this folder. If you reinstall the app later, it starts with default settings. Mopper would send it to the Recycle Bin, so you can restore it."
        };
        let mut inside: Vec<(String, u64)> = tree.children.iter().map(|n| (n.name.clone(), n.bytes)).collect();
        if tree.other_bytes > 0 {
            inside.push(("Files".into(), tree.other_bytes));
        }
        inside.sort_by(|a, b| b.1.cmp(&a.1));
        inside.truncate(6);
        cx.send(ScanEvent::Finding(Finding {
            group: Group::Leftovers,
            title: c.name.clone(),
            app: format!("In {}", c.place),
            paths: vec![c.path.clone()],
            bytes,
            files: tree.files,
            newest: tree.newest,
            confidence: Confidence::Possible,
            action: Action::Recycle,
            consequence: consequence.into(),
            evidence,
            personal,
            inside,
            preselect: false,
            rebuilt: false,
        }));
    });
}

fn find_personal(node: &DirNode, path: &Path, depth: u32, out: &mut Vec<PersonalData>) {
    if depth > 3 {
        return;
    }
    for c in &node.children {
        let p = path.join(&c.name);
        if let Some(label) = personal_label(&c.name) {
            if c.bytes > 0 {
                out.push(PersonalData { label: label.into(), path: p, bytes: c.bytes });
            }
        } else {
            find_personal(c, &p, depth + 1, out);
        }
    }
}

fn walk_drive(cx: &Ctx, i: usize, d: &Drive) {
    let started = Instant::now();
    let pr = &cx.progress;
    for c in [&pr.counters.files, &pr.counters.dirs, &pr.counters.bytes, &pr.counters.denied] {
        c.store(0, Relaxed);
    }
    pr.drive.store(i, Relaxed);
    cx.send(ScanEvent::Phase(format!("Scanning {}", d.root.display())));

    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut root_bytes = 0;
    let _ = list_dir(&d.root, &mut |e| {
        if e.is_dir {
            if !e.is_link {
                dirs.push(e.name);
            }
        } else {
            root_bytes += e.size;
            files.push((e.name, e.size));
        }
    });
    files.sort_by(|a, b| b.1.cmp(&a.1));
    pr.counters.bytes.fetch_add(root_bytes, Relaxed);
    cx.send(ScanEvent::DriveRootFiles { drive: i, files, bytes: root_bytes });

    let w = Walker { cancel: &cx.cancel, counters: &pr.counters, keep_min: MB, older_than: 0 };
    dirs.par_iter().for_each(|name| {
        let node = w.walk(&d.root.join(name), name.clone());
        if !cx.cancelled() {
            cx.send(ScanEvent::DriveChild { drive: i, node });
        }
    });
    pr.drive.store(usize::MAX, Relaxed);
    if !cx.cancelled() {
        let c = &pr.counters;
        cx.send(ScanEvent::DriveDone {
            drive: i,
            seconds: started.elapsed().as_secs_f32(),
            files: c.files.load(Relaxed),
            dirs: c.dirs.load(Relaxed),
            bytes: c.bytes.load(Relaxed),
            unreadable: c.denied.load(Relaxed),
        });
    }
}

