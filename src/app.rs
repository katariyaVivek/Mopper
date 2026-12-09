//! The Mopper window: one screen, Water look (decisions 16 and 17).
//!
//! Left: free space, the selected drive's tank, the largest folders beside it,
//! and the other drives. Right: Windows-managed storage, then the two fixed
//! cleanup groups (decision 12). Bottom: a dock whose button names what
//! cleaning would do (decision 10). Everything opens in place; nothing opens a
//! new page. Layout, palette and copy rules are in docs/wireframes.md.

use crate::clean::{self, Receipt};
use crate::knowledge;
use crate::model::*;
use crate::platform::{self, is_within, InstalledApp, KnownDirs, WinTool};
use crate::scanner::{Command, Scan};
use eframe::egui::{
    self, text::LayoutJob, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily,
    FontId, Frame, Margin, Pos2, Rect, RichText, Sense, Shape, Stroke, TextFormat, Ui, Vec2,
};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ------------------------------------------------------------- palette --
// Contrast ratios (WCAG) are listed in docs/wireframes.md.

const ABYSS: Color32 = Color32::from_rgb(0x07, 0x13, 0x1F);
const DEEP: Color32 = Color32::from_rgb(0x0C, 0x1E, 0x2E);
const CURRENT: Color32 = Color32::from_rgb(0x12, 0x29, 0x3D);
const SHORE: Color32 = Color32::from_rgb(0x1E, 0x3A, 0x52);
const OUTLINE: Color32 = Color32::from_rgb(0x59, 0x7C, 0x98);
const FOAM: Color32 = Color32::from_rgb(0xEA, 0xF3, 0xFA);
const MIST: Color32 = Color32::from_rgb(0x93, 0xAE, 0xC4);
const WATER: Color32 = Color32::from_rgb(0x0B, 0x70, 0xA4);
const SHALLOWS: Color32 = Color32::from_rgb(0x8F, 0xD8, 0xFF);
const SAFE: Color32 = Color32::from_rgb(0x3C, 0xCB, 0x9A);
const CAUTION: Color32 = Color32::from_rgb(0xF2, 0xB4, 0x53);

const SIZE_COL: f32 = 112.0;
const ROW_H: f32 = 40.0;
/// Rows smaller than this sit behind "Show N more" (fixed per finding, so
/// rows never move on their own).
const SMALL_ROW: u64 = 100 * 1024 * 1024;

fn semi() -> FontFamily {
    FontFamily::Name("semi".into())
}

// --------------------------------------------------------------- state --

#[derive(Clone, Copy, PartialEq)]
enum DriveStatus {
    NotScanned,
    Queued,
    Scanning(Instant),
    Done(f32),
}

struct DriveState {
    info: Drive,
    tree: DirNode,
    root_files: Vec<(String, u64)>,
    status: DriveStatus,
}

impl DriveState {
    fn letter(&self) -> String {
        let s = self.info.root.display().to_string();
        let t = s.trim_end_matches(['\\', '/']);
        if t.len() <= 2 {
            return if t.is_empty() { s } else { t.to_string() };
        }
        // Not a drive letter (the Linux dev build scans a folder): use its name.
        self.info.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(s)
    }
    fn scanned(&self) -> bool {
        matches!(self.status, DriveStatus::Done(_))
    }
}

/// Something Windows manages that Mopper explains but never cleans.
struct Managed {
    name: &'static str,
    consequence: &'static str,
    bytes: Option<u64>,
    action: ManagedAction,
}

#[derive(Clone, Copy, PartialEq)]
enum ManagedAction {
    Tool(WinTool),
    Directions(&'static str),
}

/// Clicks collected while drawing, applied afterwards.
#[derive(Default)]
struct Clicks {
    toggle_check: Option<usize>,
    toggle_open: Option<usize>,
    group_box: Option<Group>,
    show_more: Option<Group>,
    managed: bool,
    directions: Option<&'static str>,
    tool: Option<WinTool>,
    explorer: Option<PathBuf>,
    folder: Option<Vec<String>>,
    drive: Option<usize>,
    scan_drive: Option<usize>,
    kept: bool,
    details: bool,
    clean: Option<CleanClick>,
}

#[derive(Clone, Copy, PartialEq)]
enum CleanClick {
    Ask,
    Confirm,
    Cancel,
}

/// Cleaning happens in place, in the dock (decision 17): a first click asks,
/// a second click deletes. Changing the selection cancels the question.
enum CleanState {
    Idle,
    Confirm,
    /// The cleaner thread, and for each finding it was given the files it
    /// has deleted so far (logged as it goes, so they are known even if it
    /// stops partway).
    Running(std::thread::JoinHandle<Vec<(usize, Result<Receipt, String>)>>, Vec<(usize, DeleteLog)>),
}

/// Files deleted so far, with their sizes, as the cleaner logs them.
type DeleteLog = Arc<Mutex<Vec<(String, u64)>>>;

/// The last cleaning, for the dock.
struct Cleaned {
    drive: usize,
    deleted: u64,
    /// Files left in place for any reason (in use, refused, new or grown).
    left_files: usize,
    problems: usize,
    refused: Option<String>,
    /// The cleaner stopped partway; `deleted` is what it logged before that.
    stopped: bool,
}

pub struct MopperApp {
    scan: Scan,
    dirs: KnownDirs,
    drives: Vec<DriveState>,
    findings: Vec<Finding>,
    checked: Vec<bool>,
    /// Arrival order per group; never re-sorted (decision 12).
    order: [Vec<usize>; 2],
    apps: Vec<InstalledApp>,
    apps_loaded: bool,
    phase: String,
    auto_done: bool,
    drive_sel: usize,
    open_row: Option<usize>,
    open_kept: bool,
    open_folder: Vec<String>,
    managed_open: bool,
    directions: Option<&'static str>,
    show_more: [bool; 2],
    details_open: bool,
    /// What cleaning did, per finding (same index as `findings`).
    outcome: Vec<Option<Result<Receipt, String>>>,
    clean_state: CleanState,
    last_clean: Option<Cleaned>,
    /// Known folders on no listed drive, which Mopper never reads.
    unlisted: Vec<(&'static str, PathBuf)>,
}

impl MopperApp {
    pub fn new(cc: &eframe::CreationContext<'_>, scan: Scan) -> Self {
        setup_style(&cc.egui_ctx);
        let _ = crate::UI_CTX.set(cc.egui_ctx.clone());
        Self::with(scan, KnownDirs::from_env())
    }

    fn with(scan: Scan, dirs: KnownDirs) -> Self {
        MopperApp {
            scan,
            dirs,
            drives: vec![],
            findings: vec![],
            checked: vec![],
            order: [vec![], vec![]],
            apps: vec![],
            apps_loaded: false,
            phase: "Starting".into(),
            auto_done: false,
            drive_sel: 0,
            open_row: None,
            open_kept: false,
            open_folder: vec![],
            managed_open: false,
            directions: None,
            show_more: [false, false],
            details_open: false,
            outcome: vec![],
            clean_state: CleanState::Idle,
            last_clean: None,
            unlisted: vec![],
        }
    }

    fn drain_events(&mut self) {
        while let Ok(e) = self.scan.events.try_recv() {
            match e {
                ScanEvent::Drives(ds) => {
                    self.drives = ds
                        .into_iter()
                        .map(|info| DriveState {
                            status: if info.kind == DriveKind::Internal { DriveStatus::Queued } else { DriveStatus::NotScanned },
                            tree: DirNode { name: info.root.display().to_string(), ..Default::default() },
                            root_files: vec![],
                            info,
                        })
                        .collect();
                }
                ScanEvent::Phase(p) => self.phase = p,
                ScanEvent::Finding(f) => {
                    self.checked.push(f.default_selected());
                    self.outcome.push(None);
                    self.order[f.group as usize].push(self.findings.len());
                    self.findings.push(f);
                }
                ScanEvent::InstalledApps(a) => {
                    self.apps = a;
                    self.apps_loaded = true;
                }
                ScanEvent::DriveRootFiles { drive, files, bytes } => {
                    if let Some(d) = self.drives.get_mut(drive) {
                        d.status = DriveStatus::Scanning(Instant::now());
                        d.tree.bytes += bytes;
                        d.tree.files += files.len() as u64;
                        d.tree.other_bytes += bytes;
                        d.root_files = files;
                    }
                }
                ScanEvent::DriveChild { drive, node } => {
                    if let Some(d) = self.drives.get_mut(drive) {
                        d.tree.bytes += node.bytes;
                        d.tree.files += node.files;
                        d.tree.unreadable += node.unreadable;
                        d.tree.children.push(node);
                        d.tree.children.sort_by(|a, b| b.bytes.cmp(&a.bytes));
                    }
                }
                ScanEvent::RecycleBin { drive, bytes } => {
                    if let Some(d) = self.drives.get_mut(drive) {
                        d.info.recycle_bin = bytes;
                    }
                }
                ScanEvent::DriveDone { drive, seconds, .. } => {
                    if let Some(d) = self.drives.get_mut(drive) {
                        d.status = DriveStatus::Done(seconds);
                    }
                }
                ScanEvent::Unlisted(u) => self.unlisted = u,
                ScanEvent::Done => {
                    self.auto_done = true;
                    self.phase = "Scan complete".into();
                }
            }
        }
    }

    /// Which drive a finding lives on. Falls back to the first drive (the
    /// Linux dev setup scans a folder that is not a real drive).
    fn drive_of(&self, f: &Finding) -> usize {
        let p = &f.paths[0];
        self.drives.iter().position(|d| is_within(p, &d.info.root)).unwrap_or(0)
    }

    fn on_drive(&self, g: Group) -> Vec<usize> {
        self.order[g as usize].iter().copied().filter(|&i| self.drive_of(&self.findings[i]) == self.drive_sel).collect()
    }

    /// (free now, recycle, kept) for the ticked findings on the selected drive.
    fn selection(&self) -> (u64, u64, u64) {
        let (mut now, mut rec, mut kept) = (0, 0, 0);
        for (i, f) in self.findings.iter().enumerate() {
            if !self.checked[i] || self.drive_of(f) != self.drive_sel {
                continue;
            }
            match f.action {
                Action::DeleteNow => now += f.reclaimable(),
                Action::Recycle => rec += f.reclaimable(),
            }
            kept += f.personal.iter().map(|p| p.bytes).sum::<u64>();
        }
        (now, rec, kept)
    }

    /// Ticked findings on the selected drive that this build can clean.
    fn cleanable_selection(&self) -> Vec<usize> {
        (0..self.findings.len())
            .filter(|&i| self.checked[i] && self.findings[i].cleanable() && self.drive_of(&self.findings[i]) == self.drive_sel)
            .collect()
    }

    fn start_cleaning(&mut self) {
        let jobs: Vec<(usize, Finding, PathBuf)> = self
            .cleanable_selection()
            .into_iter()
            .map(|i| (i, self.findings[i].clone(), self.drives[self.drive_sel].info.root.clone()))
            .collect();
        if jobs.is_empty() {
            self.clean_state = CleanState::Idle;
            return;
        }
        let dirs = self.dirs.clone();
        let ctx = crate::UI_CTX.get().cloned();
        let logs: Vec<(usize, DeleteLog)> = jobs.iter().map(|j| (j.0, DeleteLog::default())).collect();
        let theirs: Vec<DeleteLog> = logs.iter().map(|l| l.1.clone()).collect();
        let spawned = std::thread::Builder::new().name("mopper-clean".into()).spawn(move || {
            let out = jobs
                .into_iter()
                .zip(theirs)
                .map(|((i, f, root), done)| (i, clean::clean_logged(&f, &dirs, &root, &done).map_err(|e| e.text())))
                .collect();
            if let Some(c) = ctx {
                c.request_repaint();
            }
            out
        });
        match spawned {
            Ok(handle) => self.clean_state = CleanState::Running(handle, logs),
            Err(e) => {
                self.clean_state = CleanState::Idle;
                self.last_clean = Some(Cleaned {
                    drive: self.drive_sel,
                    deleted: 0,
                    left_files: 0,
                    problems: 0,
                    refused: Some(format!("Mopper couldn't start cleaning ({e}).")),
                    stopped: false,
                });
            }
        }
    }

    fn finish_cleaning(&mut self) {
        let CleanState::Running(h, logs) = std::mem::replace(&mut self.clean_state, CleanState::Idle) else { return };
        let Ok(results) = h.join() else {
            self.after_stop(&logs);
            return;
        };
        let mut sum = Cleaned { drive: self.drive_sel, deleted: 0, left_files: 0, problems: 0, refused: None, stopped: false };
        for (i, res) in results {
            match &res {
                Ok(r) => {
                    let d = self.drive_of(&self.findings[i]);
                    let f = &mut self.findings[i];
                    f.bytes = f.bytes.saturating_sub(r.deleted_bytes);
                    f.files = f.files.saturating_sub(r.deleted_files);
                    f.seen.retain(|s| !r.deleted.iter().any(|d| d.0 == s.0));
                    f.inside = r.in_use.iter().chain(&r.denied).chain(&r.changed).take(6).cloned().collect();
                    self.checked[i] = false;
                    if let Some(dr) = self.drives.get_mut(d) {
                        // Move by the measured change, so the tank and "free" stay
                        // consistent with the reading taken at scan time.
                        let gained = r.free_gained().unwrap_or(r.deleted_bytes as i64);
                        dr.info.free = (dr.info.free as i64 + gained).max(0) as u64;
                    }
                    sum.drive = d;
                    sum.deleted += r.deleted_bytes;
                    sum.left_files += r.left().0;
                    sum.problems += r.problems.len();
                }
                Err(e) => sum.refused = Some(e.clone()),
            }
            self.outcome[i] = Some(res);
        }
        self.last_clean = Some(sum);
    }

    /// The cleaner thread stopped partway (it panicked). Each finding it was
    /// given loses exactly the files logged as deleted, is unticked so a
    /// second click can't act on stale numbers, and says it stopped. The
    /// dock says the same. Nothing else is assumed.
    fn after_stop(&mut self, logs: &[(usize, DeleteLog)]) {
        let mut all = Vec::new();
        for (i, log) in logs {
            let done = log.lock().unwrap_or_else(|p| p.into_inner()).clone();
            let d = self.drive_of(&self.findings[*i]);
            let f = &mut self.findings[*i];
            let r = Receipt::stopped_partway(f.bytes, done.clone());
            let gone = |name: &str| r.deleted.iter().any(|x| x.0 == name);
            f.bytes = f.bytes.saturating_sub(r.deleted_bytes);
            f.files = f.files.saturating_sub(r.deleted_files);
            f.seen.retain(|s| !gone(&s.0));
            f.inside.retain(|s| !gone(&s.0));
            self.checked[*i] = false;
            if let Some(dr) = self.drives.get_mut(d) {
                dr.info.free = dr.info.free.saturating_add(r.deleted_bytes);
            }
            self.outcome[*i] = Some(Ok(r));
            all.extend(done);
        }
        self.last_clean = Some(stopped_partway(self.drive_sel, &all));
    }

    fn managed(&self) -> Vec<Managed> {
        let Some(d) = self.drives.get(self.drive_sel) else { return vec![] };
        let root_file = |n: &str| d.root_files.iter().find(|f| f.0.eq_ignore_ascii_case(n)).map(|f| f.1);
        let mut v = Vec::new();
        if let Some(old) = d.tree.child("Windows.old") {
            v.push(Managed {
                name: "Previous Windows",
                consequence: "Removing it gives up going back to the last Windows version.",
                bytes: Some(old.bytes),
                action: ManagedAction::Tool(WinTool::StorageSettings),
            });
        }
        if d.info.recycle_bin > 0 {
            v.push(Managed {
                name: "Recycle Bin",
                consequence: "Files you deleted. Emptying it makes them unrecoverable.",
                bytes: Some(d.info.recycle_bin),
                action: ManagedAction::Tool(WinTool::RecycleBin),
            });
        }
        if let Some(b) = root_file("hiberfil.sys") {
            v.push(Managed {
                name: "Hibernation file",
                consequence: "Turning hibernation off removes it. Hibernate and Fast Startup stop working.",
                bytes: Some(b),
                action: ManagedAction::Directions("Open Terminal as administrator and run: powercfg /h off. Run powercfg /h on to undo."),
            });
        }
        if let Some(b) = root_file("pagefile.sys") {
            v.push(Managed {
                name: "Page file",
                consequence: "Windows uses it as extra memory. Making it smaller can make apps fail when memory runs out.",
                bytes: Some(b),
                action: ManagedAction::Tool(WinTool::PerformanceOptions),
            });
        }
        if !v.is_empty() {
            v.push(Managed {
                name: "Restore points",
                consequence: "Older points let you undo bad updates and installs. Mopper can't measure them without admin rights.",
                bytes: None,
                action: ManagedAction::Tool(WinTool::SystemProtection),
            });
        }
        v
    }
}

impl eframe::App for MopperApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.drain_events();
        if let CleanState::Running(h, _) = &self.clean_state {
            if h.is_finished() {
                self.finish_cleaning();
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(50));
            }
        }
        // Repaint only while a drive is being walked (for the file counter);
        // otherwise only scan events and input wake the window.
        if self.scan.progress.drive.load(Relaxed) != usize::MAX {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        if self.drive_sel >= self.drives.len() {
            self.drive_sel = 0;
        }
        let mut c = Clicks::default();

        egui::Panel::top("header")
            .resizable(false)
            .exact_size(48.0)
            .show_separator_line(false)
            .frame(Frame::new().fill(ABYSS).inner_margin(Margin::symmetric(16, 0)).stroke(Stroke::new(1.0, SHORE)))
            .show(ui, |ui| self.header(ui));
        egui::Panel::bottom("dock")
            .resizable(false)
            .exact_size(68.0)
            .show_separator_line(false)
            .frame(Frame::new().fill(DEEP).inner_margin(Margin::symmetric(16, 0)).stroke(Stroke::new(1.0, SHORE)))
            .show(ui, |ui| self.dock(ui, &mut c));
        egui::CentralPanel::default()
            .frame(Frame::new().fill(ABYSS).inner_margin(Margin { left: 16, right: 6, top: 12, bottom: 12 }))
            .show(ui, |ui| {
                if ui.available_width() >= 1100.0 - 22.0 {
                    let h = ui.available_height();
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 18.0;
                        let down = egui::Layout::top_down(egui::Align::Min);
                        ui.allocate_ui_with_layout(Vec2::new(300.0, h), down, |ui| {
                            ui.set_width(300.0);
                            egui::ScrollArea::vertical().id_salt("left").auto_shrink([false, false]).show(ui, |ui| {
                                self.left_column(ui, &mut c);
                            });
                        });
                        ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), h), down, |ui| self.checklist(ui, &mut c, false));
                    });
                } else {
                    self.narrow_strip(ui, &mut c);
                    self.checklist(ui, &mut c, true);
                }
            });
        self.apply(c);
    }
}

impl MopperApp {
    fn apply(&mut self, c: Clicks) {
        // The question names an amount; any change to what it covers withdraws it.
        let selection_changed = c.toggle_check.is_some() || c.group_box.is_some() || c.drive.is_some_and(|d| d != self.drive_sel);
        if selection_changed && matches!(self.clean_state, CleanState::Confirm) {
            self.clean_state = CleanState::Idle;
        }
        if selection_changed {
            self.last_clean = None;
        }
        match c.clean {
            Some(CleanClick::Ask) if matches!(self.clean_state, CleanState::Idle) => self.clean_state = CleanState::Confirm,
            Some(CleanClick::Cancel) if matches!(self.clean_state, CleanState::Confirm) => self.clean_state = CleanState::Idle,
            Some(CleanClick::Confirm) if matches!(self.clean_state, CleanState::Confirm) && !selection_changed => self.start_cleaning(),
            _ => {}
        }
        if let Some(i) = c.toggle_check {
            self.checked[i] = !self.checked[i];
        }
        if let Some(i) = c.toggle_open {
            self.open_row = if self.open_row == Some(i) { None } else { Some(i) };
            self.open_kept = false;
        }
        if c.kept {
            self.open_kept = !self.open_kept;
        }
        if let Some(g) = c.group_box {
            // The group box ticks verified, recommended items only.
            let idx: Vec<usize> = self.on_drive(g).into_iter().filter(|&i| self.findings[i].default_selected()).collect();
            let all = idx.iter().all(|&i| self.checked[i]);
            for i in idx {
                self.checked[i] = !all;
            }
        }
        if let Some(g) = c.show_more {
            self.show_more[g as usize] = !self.show_more[g as usize];
        }
        if c.managed {
            self.managed_open = !self.managed_open;
        }
        if let Some(d) = c.directions {
            self.directions = if self.directions == Some(d) { None } else { Some(d) };
        }
        if let Some(t) = c.tool {
            platform::open_tool(t);
        }
        if let Some(p) = c.explorer {
            platform::show_in_explorer(&p);
        }
        if let Some(p) = c.folder {
            // Clicking the open folder closes it; clicking another opens that one.
            self.open_folder = if self.open_folder == p { p[..p.len() - 1].to_vec() } else { p };
        }
        if let Some(d) = c.drive {
            if d != self.drive_sel {
                self.drive_sel = d;
                self.open_folder.clear();
                self.open_row = None;
            }
        }
        if let Some(d) = c.scan_drive {
            if let Some(s) = self.drives.get_mut(d) {
                s.status = DriveStatus::Queued;
                let _ = self.scan.commands.send(Command::ScanDrive(d));
            }
        }
        if c.details {
            self.details_open = !self.details_open;
        }
    }

    // ------------------------------------------------------------ header --

    fn header(&self, ui: &mut Ui) {
        let rect = ui.max_rect();
        let p = ui.painter();
        let y = rect.center().y;
        // Small tank mark.
        let mark = Rect::from_min_size(Pos2::new(rect.min.x, y - 9.0), Vec2::new(14.0, 18.0));
        p.rect_filled(Rect::from_min_max(Pos2::new(mark.min.x, mark.center().y), mark.max), 3.0, WATER);
        p.rect_stroke(mark, 3.0, Stroke::new(2.0, OUTLINE), egui::StrokeKind::Inside);
        p.text(Pos2::new(rect.min.x + 24.0, y), Align2::LEFT_CENTER, "Mopper", FontId::new(15.0, semi()), FOAM);

        let pill_text = "Cleans the thumbnail cache only";
        let g = p.layout_no_wrap(pill_text.into(), FontId::proportional(12.0), MIST);
        let pill = Rect::from_min_size(Pos2::new(rect.max.x - g.size().x - 20.0, y - 11.0), Vec2::new(g.size().x + 20.0, 22.0));
        p.rect_stroke(pill, 11.0, Stroke::new(1.0, SHORE), egui::StrokeKind::Inside);
        p.galley(Pos2::new(pill.min.x + 10.0, y - g.size().y / 2.0), g, MIST);
        let status = self.status_line();
        p.text(Pos2::new(pill.min.x - 12.0, y), Align2::RIGHT_CENTER, status, FontId::proportional(13.0), MIST);
        ui.interact(pill, ui.scope_id().with("ro"), Sense::hover())
            .on_hover_text("This build deletes only File Explorer's thumbnail and icon cache, and only after you confirm. Everything else is read-only.");
    }

    fn status_line(&self) -> String {
        let c = &self.scan.progress.counters;
        if let Some(d) = self.drives.iter().find(|d| matches!(d.status, DriveStatus::Scanning(_))) {
            let secs = match d.status {
                DriveStatus::Scanning(t) => t.elapsed().as_secs(),
                _ => 0,
            };
            let why = match crate::pace::reason() {
                crate::pace::INPUT => " · going slower while you use the PC",
                crate::pace::DISK => " · going slower while another app writes to disk",
                _ => "",
            };
            return format!("Scanning {} · {} files · {} s{why}", d.letter(), fmt_count(c.files.load(Relaxed)), secs);
        }
        let Some(sel) = self.drives.get(self.drive_sel) else { return self.phase.clone() };
        match sel.status {
            DriveStatus::Done(s) => {
                let others: Vec<String> = self.drives.iter().enumerate().filter(|(i, d)| *i != self.drive_sel && d.scanned()).map(|(_, d)| d.letter()).collect();
                let tail = match others.len() {
                    0 => String::new(),
                    1 => format!(" · {} done", others[0]),
                    _ => format!(" · {} and {} done", others[..others.len() - 1].join(", "), others[others.len() - 1]),
                };
                format!("{} · {} files · {:.0} s{tail}", sel.letter(), fmt_count(sel.tree.files), s)
            }
            DriveStatus::NotScanned => format!("{} not scanned", sel.letter()),
            _ => self.phase.clone(),
        }
    }

    // -------------------------------------------------------------- dock --

    fn dock(&self, ui: &mut Ui, c: &mut Clicks) {
        let rect = ui.max_rect();
        let y = rect.center().y;
        let letter = self.drives.get(self.drive_sel).map(|d| d.letter()).unwrap_or_default();
        let free = self.drives.get(self.drive_sel).map(|d| d.info.free).unwrap_or(0);
        let (now, rec, _) = self.selection();
        let can: u64 = self.cleanable_selection().iter().map(|&i| self.findings[i].reclaimable()).sum();
        let later = (now + rec).saturating_sub(can);
        let running = matches!(self.clean_state, CleanState::Running(..));
        let confirm = matches!(self.clean_state, CleanState::Confirm);

        let (label, enabled) = if running {
            ("Cleaning…".to_string(), false)
        } else if confirm {
            (format!("Delete {} for good", fmt_bytes(can)), true)
        } else if can > 0 {
            (format!("Clean {} now", fmt_bytes(can)), true)
        } else if now + rec == 0 {
            ("Nothing selected".to_string(), false)
        } else if rec == 0 {
            (format!("Free ~{} now", fmt_bytes(now)), false)
        } else if now == 0 {
            (format!("Recycle {}", fmt_bytes(rec)), false)
        } else {
            (format!("Free ~{} now · Recycle {}", fmt_bytes(now), fmt_bytes(rec)), false)
        };
        let p = ui.painter().clone();
        let g = p.layout_no_wrap(label, FontId::new(15.0, semi()), if enabled { FOAM } else { MIST });
        let b = Rect::from_min_size(Pos2::new(rect.max.x - g.size().x - 40.0, y - 22.0), Vec2::new(g.size().x + 40.0, 44.0));
        if enabled {
            p.rect_filled(b, 8.0, WATER);
        } else {
            p.rect_stroke(b, 8.0, Stroke::new(1.0, SHORE), egui::StrokeKind::Inside);
        }
        p.galley(b.center() - g.size() / 2.0, g, MIST);
        let r = ui.interact(b, ui.scope_id().with("clean"), if enabled { Sense::click() } else { Sense::hover() });
        let r = if enabled {
            r.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            r.on_hover_text("This build cleans only File Explorer's thumbnail and icon cache. Cleaning other items comes in a later build.")
        };
        if r.clicked() {
            c.clean = Some(if confirm { CleanClick::Confirm } else { CleanClick::Ask });
        }
        let mut note_x = b.min.x - 16.0;
        if confirm {
            let cg = p.layout_no_wrap("Cancel".into(), FontId::proportional(15.0), FOAM);
            let cb = Rect::from_min_size(Pos2::new(b.min.x - 12.0 - cg.size().x - 32.0, y - 22.0), Vec2::new(cg.size().x + 32.0, 44.0));
            p.rect_stroke(cb, 8.0, Stroke::new(1.0, OUTLINE), egui::StrokeKind::Inside);
            p.galley(cb.center() - cg.size() / 2.0, cg, FOAM);
            if ui.interact(cb, ui.scope_id().with("cancel"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                c.clean = Some(CleanClick::Cancel);
            }
            note_x = cb.min.x - 16.0;
        }
        let note = if running {
            "Deleting the selected cache files…".to_string()
        } else if confirm {
            "Can't be undone · never more than shown · Explorer rebuilds it".to_string()
        } else if can > 0 && later > 0 {
            format!("This build cleans only the thumbnail cache · the other {} stays", fmt_bytes(later))
        } else if can > 0 {
            "Deleted for good · File Explorer rebuilds it".to_string()
        } else {
            "This build cleans only the thumbnail cache".to_string()
        };
        let note_color = if confirm { CAUTION } else { MIST };
        p.text(Pos2::new(note_x, y), Align2::RIGHT_CENTER, note, FontId::proportional(12.0), note_color);

        // The result stays until the selection changes.
        let done = self.last_clean.as_ref().filter(|l| l.drive == self.drive_sel && !running);
        let (primary, secondary) = if let Some(l) = done {
            result_lines(l, &letter, free)
        } else {
            let primary = if now + rec == 0 { format!("Nothing selected on {letter}") } else { format!("{} selected on {letter}", fmt_bytes(now + rec)) };
            let mut secondary = format!("{letter} would have about {} free", fmt_bytes(free + now));
            if rec > 0 {
                secondary.push_str(&format!(" · {} more after you empty the Bin", fmt_bytes(rec)));
            }
            (primary, secondary)
        };
        p.text(Pos2::new(rect.min.x, y - 9.0), Align2::LEFT_CENTER, primary, FontId::new(15.0, semi()), FOAM);
        p.text(Pos2::new(rect.min.x, y + 11.0), Align2::LEFT_CENTER, secondary, FontId::proportional(13.0), MIST);
    }

    // ------------------------------------------------------- left column --

    fn left_column(&self, ui: &mut Ui, c: &mut Clicks) {
        let Some(d) = self.drives.get(self.drive_sel) else {
            ui.label(RichText::new("Looking for drives…").color(MIST));
            return;
        };
        let (now, _, _) = self.selection();
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.label(RichText::new(format!("{} free", fmt_bytes(d.info.free))).size(28.0).family(semi()).color(FOAM));
        let after = if now > 0 { format!("about {} after cleaning", fmt_bytes(d.info.free + now)) } else { " ".into() };
        ui.label(RichText::new(after).size(13.0).color(SHALLOWS));
        ui.add_space(14.0);

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            let drawn = self.tank(ui, d, now, Vec2::new(88.0, 320.0));
            ui.vertical(|ui| {
                ui.set_width(198.0);
                self.largest(ui, d, c);
            });
            let _ = drawn;
        });
        ui.add_space(8.0);
        legend(ui);
        let px = 316.0 * now as f32 / d.info.total.max(1) as f32;
        let cap = if now > 0 && px < 1.0 {
            format!("{} · a {} change is too small to draw", d.letter(), fmt_bytes(now))
        } else {
            format!("{} · {} capacity", d.letter(), fmt_bytes(d.info.total))
        };
        ui.add_space(2.0);
        ui.label(RichText::new(cap).size(12.0).color(MIST));
        ui.add_space(16.0);
        self.other_drives(ui, c);
        self.unlisted_note(ui);
    }

    /// Known folders Mopper can't reach through any drive listed here, e.g.
    /// AppData redirected to `\\server\share`. Without this they would be
    /// missing from the list with no word why.
    fn unlisted_note(&self, ui: &mut Ui) {
        if self.unlisted.is_empty() {
            return;
        }
        let names: Vec<&str> = self.unlisted.iter().map(|u| u.0).collect();
        let names = match names.as_slice() {
            [one] => one.to_string(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
            [] => String::new(),
        };
        ui.add_space(12.0);
        ui.label(RichText::new(format!("Not counted: {names}")).size(13.0).color(CAUTION));
        ui.add_space(2.0);
        let one = self.unlisted.len() == 1;
        for (name, path) in &self.unlisted {
            let at = if one { format!("It's at {}.", path.display()) } else { format!("{name} is at {}.", path.display()) };
            small_wrapped(ui, &at, 0.0);
        }
        let why = if one {
            "That isn't on any drive listed here, so Mopper doesn't read it: nothing there is counted or cleaned."
        } else {
            "Those aren't on any drive listed here, so Mopper doesn't read them: nothing there is counted or cleaned."
        };
        small_wrapped(ui, why, 0.0);
    }

    /// The tank: Windows' measured occupancy (solid) and the level after the
    /// current selection (dashed). Animates once when the level changes.
    fn tank(&self, ui: &mut Ui, d: &DriveState, now: u64, size: Vec2) -> Rect {
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let p = ui.painter();
        let inner = rect.shrink(2.0);
        let total = d.info.total.max(1) as f32;
        let used = d.info.total.saturating_sub(d.info.free) as f32;
        let ctx = ui.ctx();
        let target = inner.height() * used / total;
        let water_h = ctx.animate_value_with_time(ui.scope_id().with(("level", self.drive_sel)), target, 0.3);
        p.rect_filled(inner, 4.0, DEEP);
        let top = inner.max.y - water_h;
        p.rect_filled(Rect::from_min_max(Pos2::new(inner.min.x, top), inner.max), CornerRadius { nw: 0, ne: 0, sw: 4, se: 4 }, WATER);
        p.line_segment([Pos2::new(inner.min.x, top + 1.0), Pos2::new(inner.max.x, top + 1.0)], Stroke::new(2.0, FOAM));
        let proj = inner.height() * now as f32 / total;
        if proj >= 1.0 {
            let target = top + proj;
            let y = ctx.animate_value_with_time(ui.scope_id().with(("proj", self.drive_sel)), target, 0.3);
            p.extend(Shape::dashed_line(&[Pos2::new(inner.min.x, y), Pos2::new(inner.max.x, y)], Stroke::new(2.0, SHALLOWS), 6.0, 4.0));
        }
        for k in 1..=4 {
            let y = inner.max.y - inner.height() * k as f32 / 5.0;
            p.line_segment([Pos2::new(inner.min.x, y), Pos2::new(inner.min.x + 8.0, y)], Stroke::new(1.0, FOAM.gamma_multiply(0.55)));
        }
        p.rect_stroke(rect, 6.0, Stroke::new(2.0, OUTLINE), egui::StrokeKind::Inside);
        rect
    }

    /// Largest folders (and big root files) by file size, opening in place.
    fn largest(&self, ui: &mut Ui, d: &DriveState, c: &mut Clicks) {
        let done = d.scanned();
        let title = format!("Largest on {} · {}", d.letter(), if done { "file sizes" } else { "so far" });
        ui.label(RichText::new(title).size(12.0).color(MIST));
        ui.add_space(4.0);
        let mut items: Vec<(String, u64, bool, u32)> = d.tree.children.iter().map(|n| (n.name.clone(), n.bytes, true, n.unreadable)).collect();
        items.extend(d.root_files.iter().filter(|f| f.1 >= 1 << 30).map(|f| (f.0.clone(), f.1, false, 0)));
        items.sort_by(|a, b| b.1.cmp(&a.1));
        items.truncate(5);
        if items.is_empty() {
            ui.label(RichText::new(if d.info.kind == DriveKind::Internal { "Measuring…" } else { "Not scanned" }).size(13.0).color(MIST));
            return;
        }
        for (name, bytes, is_dir, unreadable) in items {
            let path = vec![name.clone()];
            let open = is_dir && self.open_folder.first() == Some(&name);
            if folder_row(ui, &name, bytes, unreadable > 0, is_dir, open, 0) && is_dir {
                c.folder = Some(path.clone());
            }
            if unreadable > 0 {
                small_note(ui, &format!("{unreadable} folder{} couldn't be read", if unreadable == 1 { "" } else { "s" }), 22.0);
            }
            if open {
                self.folder_detail(ui, d, &path, c, 1);
            }
        }
    }

    fn folder_detail(&self, ui: &mut Ui, d: &DriveState, path: &[String], c: &mut Clicks, depth: usize) {
        let Some(node) = node_at(&d.tree, path) else { return };
        let indent = 22.0 + 10.0 * (depth as f32 - 1.0);
        let mut full = d.info.root.clone();
        for s in path {
            full.push(s);
        }
        let cx = knowledge::Context { dirs: &self.dirs, apps: &self.apps, apps_loaded: self.apps_loaded };
        let ex = knowledge::explain(&full, false, &cx);
        let first = ex.consequence.split(". ").next().unwrap_or("").trim_end_matches('.');
        if !first.is_empty() {
            let r = small_wrapped(ui, &format!("{first}."), indent);
            let why = ex.evidence.join("\n");
            if !why.is_empty() {
                r.on_hover_text(format!("{}\n\n{why}", ex.badge));
            }
        }
        if ex.verdict == knowledge::Verdict::Personal {
            small_note(ui, "Your own files. Mopper never selects these.", indent);
        }
        for child in node.children.iter().take(6) {
            let mut p = path.to_vec();
            p.push(child.name.clone());
            let open = self.open_folder.starts_with(&p);
            if folder_row(ui, &child.name, child.bytes, child.unreadable > 0, true, open, depth) && depth < 3 {
                c.folder = Some(p.clone());
            }
            if open && depth < 3 {
                self.folder_detail(ui, d, &p, c, depth + 1);
            }
        }
        if node.other_bytes > 0 {
            folder_row(ui, "Files and small folders", node.other_bytes, false, false, false, depth);
        }
        ui.horizontal(|ui| {
            ui.add_space(indent);
            if link(ui, "Show in Explorer", 12.0) {
                c.explorer = Some(full.clone());
            }
        });
        ui.add_space(4.0);
    }

    fn other_drives(&self, ui: &mut Ui, c: &mut Clicks) {
        for (i, d) in self.drives.iter().enumerate() {
            if i == self.drive_sel {
                continue;
            }
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 44.0), Sense::click());
            let p = ui.painter();
            if resp.hovered() {
                p.rect_filled(rect, 6.0, CURRENT);
            }
            let t = Rect::from_min_size(Pos2::new(rect.min.x + 4.0, rect.center().y - 13.0), Vec2::new(18.0, 26.0));
            mini_tank(p, t, d);
            let x = t.max.x + 12.0;
            let label = if d.info.label.is_empty() { kind_name(d.info.kind).to_string() } else { d.info.label.clone() };
            let job = two_tone(&d.letter(), &format!("  {label}"), 15.0, 13.0);
            p.galley(Pos2::new(x, rect.min.y + 4.0), p.layout_job(job), FOAM);
            let sub = format!("{} free of {}", fmt_bytes(d.info.free), fmt_bytes(d.info.total));
            p.text(Pos2::new(x, rect.min.y + 32.0), Align2::LEFT_CENTER, sub, FontId::proportional(13.0), MIST);
            if d.status == DriveStatus::NotScanned {
                let r = Rect::from_min_size(Pos2::new(rect.max.x - 52.0, rect.center().y - 12.0), Vec2::new(48.0, 24.0));
                let b = ui.interact(r, ui.scope_id().with(("scan", i)), Sense::click());
                ui.painter().text(r.center(), Align2::CENTER_CENTER, "Scan", FontId::proportional(13.0), SHALLOWS);
                if b.clicked() {
                    c.scan_drive = Some(i);
                    continue;
                }
            }
            if resp.clicked() {
                c.drive = Some(i);
            }
        }
    }

    // ------------------------------------------------------- narrow strip --

    fn narrow_strip(&self, ui: &mut Ui, c: &mut Clicks) {
        let Some(d) = self.drives.get(self.drive_sel) else { return };
        let (now, _, _) = self.selection();
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(Vec2::new(44.0, 68.0), Sense::hover());
            mini_tank(ui.painter(), r, d);
            ui.add_space(8.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(RichText::new(format!("{} free", fmt_bytes(d.info.free))).size(28.0).family(semi()).color(FOAM));
                let after = if now > 0 { format!("about {} after cleaning · {}", fmt_bytes(d.info.free + now), d.letter()) } else { d.letter() };
                ui.label(RichText::new(after).size(13.0).color(SHALLOWS));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(10.0);
                if link(ui, if self.details_open { "Hide drive details" } else { "Drive details" }, 13.0) {
                    c.details = true;
                }
                for (i, dr) in self.drives.iter().enumerate().rev() {
                    let txt = if i == self.drive_sel { format!("{} {} free", dr.letter(), fmt_bytes(dr.info.free)) } else { format!("{} {}", dr.letter(), fmt_bytes(dr.info.free)) };
                    if chip(ui, &txt, i == self.drive_sel) {
                        c.drive = Some(i);
                    }
                }
            });
        });
        if self.details_open {
            ui.add_space(8.0);
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(260.0);
                    self.largest(ui, d, c);
                });
                ui.vertical(|ui| {
                    ui.set_width(300.0);
                    self.other_drives(ui, c);
                });
            });
        }
        // Shown without opening the details: it explains what the list lacks.
        self.unlisted_note(ui);
        ui.add_space(8.0);
        let r = ui.available_rect_before_wrap();
        ui.painter().line_segment([Pos2::new(r.min.x - 16.0, r.min.y), Pos2::new(r.max.x + 6.0, r.min.y)], Stroke::new(1.0, SHORE));
        ui.add_space(4.0);
    }

    // ---------------------------------------------------------- checklist --

    fn checklist(&self, ui: &mut Ui, c: &mut Clicks, narrow: bool) {
        egui::ScrollArea::vertical().id_salt("list").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.set_width(ui.available_width() - 6.0);
            let managed = self.managed();
            if !managed.is_empty() {
                self.managed_block(ui, &managed, c);
                ui.add_space(10.0);
            }
            self.group(ui, Group::CachesTemp, c, narrow);
            ui.add_space(10.0);
            self.group(ui, Group::Leftovers, c, narrow);
            ui.add_space(16.0);
        });
    }

    fn managed_block(&self, ui: &mut Ui, items: &[Managed], c: &mut Clicks) {
        let measured: u64 = items.iter().filter_map(|m| m.bytes).sum();
        let fill = if self.managed_open { CURRENT } else { DEEP };
        Frame::new().fill(fill).stroke(Stroke::new(1.0, SHORE)).corner_radius(8.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 50.0), Sense::click());
            let p = ui.painter();
            let letter = self.drives.get(self.drive_sel).map(|d| d.letter()).unwrap_or_default();
            let job = two_tone(&format!("Windows-managed storage on {letter}"), " · measured", 15.0, 13.0);
            p.galley(Pos2::new(rect.min.x + 16.0, rect.min.y + 7.0), p.layout_job(job), FOAM);
            let names: Vec<&str> = items.iter().map(|m| m.name).collect();
            let preview = if names.len() > 3 {
                format!("{}, {}, {} and {} more · not part of this cleanup", names[0], names[1], names[2].to_lowercase(), names.len() - 3)
            } else {
                format!("{} · not part of this cleanup", names.join(", "))
            };
            let w = rect.width() - 16.0 - SIZE_COL - 40.0;
            p.galley(Pos2::new(rect.min.x + 16.0, rect.min.y + 27.0), trunc(p, &preview, 13.0, MIST, w, false), MIST);
            size_text(p, rect, &fmt_bytes(measured), FOAM);
            disclosure(p, rect, self.managed_open);
            if resp.clicked() {
                c.managed = true;
            }
            if !self.managed_open {
                return;
            }
            for m in items {
                hline(ui);
                let (label, act) = match m.action {
                    ManagedAction::Tool(t) => (t.label(), m.action),
                    ManagedAction::Directions(_) => ("How to turn off", m.action),
                };
                let width = ui.available_width();
                let (lg, cg) = ui.fonts_mut(|fo| {
                    let lg = fo.layout_no_wrap(label.into(), FontId::proportional(13.0), SHALLOWS);
                    let cons_w = (width - 40.0 - SIZE_COL - 12.0 - lg.size().x - 16.0 - 200.0).max(60.0);
                    let mut job = LayoutJob::single_section(m.consequence.into(), TextFormat { font_id: FontId::proportional(13.0), color: MIST, ..Default::default() });
                    job.wrap.max_width = cons_w;
                    (lg, fo.layout_job(job))
                });
                let (rect, _) = ui.allocate_exact_size(Vec2::new(width, (cg.size().y + 20.0).max(48.0)), Sense::hover());
                let p = ui.painter();
                p.text(Pos2::new(rect.min.x + 28.0, rect.center().y), Align2::LEFT_CENTER, m.name, FontId::proportional(15.0), FOAM);
                let lr = Rect::from_min_size(Pos2::new(rect.max.x - 40.0 - SIZE_COL - 12.0 - lg.size().x, rect.center().y - lg.size().y / 2.0), lg.size());
                p.galley(Pos2::new(rect.min.x + 200.0, rect.center().y - cg.size().y / 2.0), cg, MIST);
                p.galley(lr.min, lg, SHALLOWS);
                let size = m.bytes.map(fmt_bytes).unwrap_or_else(|| "not measured".into());
                size_text(p, rect, &size, if m.bytes.is_some() { FOAM } else { MIST });
                let r = ui.interact(lr.expand(4.0), ui.scope_id().with(("act", m.name)), Sense::click());
                if r.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if r.clicked() {
                    match act {
                        ManagedAction::Tool(t) => c.tool = Some(t),
                        ManagedAction::Directions(d) => c.directions = Some(d),
                    }
                }
                if let ManagedAction::Directions(d) = m.action {
                    if self.directions == Some(d) {
                        ui.horizontal(|ui| {
                            ui.add_space(28.0);
                            ui.add(egui::Label::new(RichText::new(d).size(13.0).color(FOAM)).wrap());
                        });
                        ui.add_space(8.0);
                    }
                }
            }
        });
    }

    fn group(&self, ui: &mut Ui, g: Group, c: &mut Clicks, narrow: bool) {
        let idx = self.on_drive(g);
        let total: u64 = idx.iter().map(|&i| self.findings[i].reclaimable()).sum();
        let (name, sub, stripe) = match g {
            Group::CachesTemp => ("Caches & temporary files", "Verified caches are selected. The group box ticks verified items only.", SAFE),
            Group::Leftovers => (
                "App leftovers",
                if self.apps_loaded { "Review before recycling. These start unchecked." } else { "Waiting for the installed-app list." },
                CAUTION,
            ),
        };
        // Header
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 56.0), Sense::hover());
        let p = ui.painter();
        p.rect_filled(Rect::from_min_size(rect.min, Vec2::new(4.0, rect.height())), 0.0, stripe);
        if g == Group::CachesTemp {
            let rec: Vec<usize> = idx.iter().copied().filter(|&i| self.findings[i].default_selected()).collect();
            let on = rec.iter().filter(|&&i| self.checked[i]).count();
            let state = if on == 0 { 0 } else if on == rec.len() { 2 } else { 1 };
            let b = Rect::from_center_size(Pos2::new(rect.min.x + 29.0, rect.center().y), Vec2::splat(18.0));
            checkbox(p, b, state);
            let r = ui.interact(b.expand(6.0), ui.scope_id().with(("gbox", g as usize)), Sense::click());
            if r.clicked() && !rec.is_empty() {
                c.group_box = Some(g);
            }
        }
        let p = ui.painter();
        p.text(Pos2::new(rect.min.x + 50.0, rect.min.y + 18.0), Align2::LEFT_CENTER, name, FontId::new(15.0, semi()), FOAM);
        let w = rect.width() - 50.0 - SIZE_COL - 52.0;
        p.galley(Pos2::new(rect.min.x + 50.0, rect.min.y + 30.0), trunc(p, sub, 13.0, MIST, w, false), MIST);
        if !idx.is_empty() {
            size_text(p, rect, &fmt_bytes(total), FOAM);
        }

        if idx.is_empty() {
            hline(ui);
            let msg = match g {
                Group::CachesTemp if !self.auto_done => "Looking…",
                Group::Leftovers if !self.apps_loaded => "Checked after caches, once the installed-app list is read.",
                _ => "Nothing found here.",
            };
            note_row(ui, msg);
            return;
        }
        let more = self.show_more[g as usize];
        let mut hidden = (0usize, 0u64, 0u64);
        for &i in &idx {
            let f = &self.findings[i];
            // Sized as first measured, so cleaning never moves a row (decision 12).
            let first_size = match &self.outcome[i] {
                Some(Ok(r)) => r.measured,
                _ => f.reclaimable(),
            };
            if !more && first_size < SMALL_ROW {
                hidden.0 += 1;
                hidden.1 += f.reclaimable();
                if self.checked[i] {
                    hidden.2 += f.reclaimable();
                }
                continue;
            }
            hline(ui);
            self.row(ui, i, c, narrow);
        }
        if hidden.0 > 0 || more {
            hline(ui);
            let text = if more {
                "Show fewer".to_string()
            } else if g == Group::CachesTemp {
                format!("Show {} more · {} of {} selected", hidden.0, fmt_bytes(hidden.2), fmt_bytes(hidden.1))
            } else {
                format!("Show {} more · {}", hidden.0, fmt_bytes(hidden.1))
            };
            ui.horizontal(|ui| {
                ui.set_height(36.0);
                ui.add_space(50.0);
                if link(ui, &text, 13.0) {
                    c.show_more = Some(g);
                }
            });
        }
        if g == Group::CachesTemp && !self.auto_done {
            hline(ui);
            note_row(ui, "Still looking…");
        }
    }

    fn row(&self, ui: &mut Ui, i: usize, c: &mut Clicks, narrow: bool) {
        let f = &self.findings[i];
        let open = self.open_row == Some(i);
        // Lay out the consequence first: the row grows to fit it (decision 8),
        // it is never cut off.
        let width = ui.available_width();
        let title_w = if narrow { 200.0 } else { 230.0 };
        let cons_dx = 50.0 + title_w + 12.0;
        let cons_w = width - 40.0 - SIZE_COL - 12.0 - cons_dx;
        let cons = (cons_w > 60.0).then(|| {
            let mut job = LayoutJob::single_section(row_line(f, self.outcome[i].as_ref()), TextFormat { font_id: FontId::proportional(13.0), color: MIST, ..Default::default() });
            job.wrap.max_width = cons_w;
            ui.fonts_mut(|fo| fo.layout_job(job))
        });
        let h = cons.as_ref().map_or(ROW_H, |g| (g.size().y + 18.0).max(ROW_H));
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, h), Sense::click());
        let p = ui.painter();
        if open {
            p.rect_filled(rect, 0.0, CURRENT);
        } else if resp.hovered() {
            p.rect_filled(rect, 0.0, DEEP);
        }
        let b = Rect::from_center_size(Pos2::new(rect.min.x + 29.0, rect.center().y), Vec2::splat(18.0));
        checkbox(p, b, if self.checked[i] { 2 } else { 0 });
        let tg = trunc(p, &f.title, 15.0, FOAM, title_w, false);
        let cut = tg.elided;
        p.galley(Pos2::new(rect.min.x + 50.0, rect.center().y - tg.size().y / 2.0), tg, FOAM);
        if let Some(g) = cons {
            p.galley(Pos2::new(rect.min.x + cons_dx, rect.center().y - g.size().y / 2.0), g, MIST);
        }
        size_text(p, rect, &fmt_bytes(f.reclaimable()), FOAM);
        disclosure(p, rect, open);
        let resp = if cut { resp.on_hover_text(&f.title) } else { resp };
        let cb = ui.interact(b.expand(8.0), ui.scope_id().with(("cb", i)), Sense::click());
        if cb.clicked() {
            c.toggle_check = Some(i);
        } else if resp.clicked() {
            c.toggle_open = Some(i);
        }
        if open {
            self.opened(ui, i, c);
        }
    }

    /// The opened row: consequence, evidence, kept data and a receipt whose
    /// amounts end on the size column's edge.
    fn opened(&self, ui: &mut Ui, i: usize, c: &mut Clicks) {
        let f = &self.findings[i];
        let kept: u64 = f.personal.iter().map(|p| p.bytes).sum();
        Frame::new().fill(CURRENT).inner_margin(Margin { left: 50, right: 40, top: 4, bottom: 16 }).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let left_w = ui.available_width() - 220.0;
                ui.vertical(|ui| {
                    ui.set_width(left_w);
                    ui.spacing_mut().item_spacing.y = 4.0;
                    if f.confidence == Confidence::Possible {
                        let badge = if f.group == Group::Leftovers { "Possible leftover" } else { "Not verified" };
                        Frame::new().stroke(Stroke::new(1.0, CAUTION)).corner_radius(10.0).inner_margin(Margin::symmetric(8, 1)).show(ui, |ui| {
                            ui.label(RichText::new(badge).size(12.0).color(CAUTION));
                        });
                        ui.add_space(4.0);
                    }
                    ui.add(egui::Label::new(RichText::new(opened_sentence(f)).size(15.0).color(FOAM)).wrap());
                    ui.add_space(8.0);
                    ui.label(RichText::new("Why Mopper thinks this").size(12.0).color(MIST));
                    for e in &f.evidence {
                        bullet(ui, e);
                    }
                    if f.newest == 0 {
                        bullet(ui, &format!("{}.", files_text(f.files)));
                    } else {
                        bullet(ui, &format!("{}. Newest file Mopper found was changed {}.", files_text(f.files), fmt_age(f.newest)));
                    }
                    if !f.inside.is_empty() {
                        let parts: Vec<String> = f.inside.iter().take(3).map(|(n, b)| format!("{n} {}", fmt_bytes(*b))).collect();
                        bullet(ui, &format!("Largest inside: {}.", parts.join(", ")));
                    }
                    if f.rebuilt {
                        bullet(ui, "The app or Windows recreates this when it's needed.");
                    }
                    for path in f.paths.iter().take(3) {
                        bullet(ui, &path.display().to_string());
                    }
                    if f.paths.len() > 3 {
                        bullet(ui, &format!("and {} more folders", f.paths.len() - 3));
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if kept > 0 {
                            let label = if f.personal.len() == 1 { f.personal[0].label.clone() } else { "Personal data".into() };
                            let verb = if self.open_kept { "hide" } else { "show" };
                            if link_color(ui, &format!("{label} kept · {} · {verb}", fmt_bytes(kept)), 13.0, FOAM) {
                                c.kept = true;
                            }
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if link(ui, "Show in Explorer", 13.0) {
                                c.explorer = Some(f.paths[0].clone());
                            }
                        });
                    });
                    if self.open_kept {
                        ui.label(RichText::new("This may be your only copy. Mopper leaves it in place unless you select it on purpose.").size(12.0).color(MIST));
                        for pd in &f.personal {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(format!("{} · {}", pd.label, fmt_bytes(pd.bytes))).size(12.0).color(FOAM));
                                if link(ui, "Show", 12.0) {
                                    c.explorer = Some(pd.path.clone());
                                }
                            });
                        }
                    }
                });
                ui.add_space(20.0);
                ui.vertical(|ui| {
                    ui.set_width(200.0);
                    match &self.outcome[i] {
                        Some(o) => what_happened(ui, o, &self.drives.get(self.drive_of(f)).map(|d| d.letter()).unwrap_or_default()),
                        None => receipt(ui, f, kept),
                    }
                });
            });
        });
    }
}

// ------------------------------------------------------------- copy --

/// The one-line consequence on a closed row. Must stay short (decision 8).
fn row_line(f: &Finding, outcome: Option<&Result<Receipt, String>>) -> String {
    match outcome {
        Some(Ok(r)) if r.stopped => return format!("Stopped partway: {} deleted. Open for why.", fmt_bytes(r.deleted_bytes)),
        Some(Ok(r)) if r.left().0 == 0 => return format!("Cleaned: {} deleted.", fmt_bytes(r.deleted_bytes)),
        Some(Ok(r)) => return format!("Cleaned: {} deleted. {} was left; open for why.", fmt_bytes(r.deleted_bytes), fmt_bytes(r.left().1)),
        Some(Err(_)) => return "Not cleaned. Open for why.".into(),
        None => {}
    }
    if f.group == Group::Leftovers {
        return match f.personal.first() {
            Some(p) => format!("No installed app matched. {} is kept.", p.label),
            None => "No installed app matched this folder.".into(),
        };
    }
    let first = f.consequence.split(". ").next().unwrap_or(&f.consequence);
    let first = first.trim_end_matches('.');
    format!("{first}.")
}

/// The opened row's lead sentence: what was observed, then what could happen.
fn opened_sentence(f: &Finding) -> String {
    match f.group {
        Group::CachesTemp => f.consequence.clone(),
        Group::Leftovers => {
            let mut s = String::from("No installed app matched this folder. Recycling it could reset an app that still uses it; you can restore it from the Recycle Bin.");
            let kept: u64 = f.personal.iter().map(|p| p.bytes).sum();
            if kept > 0 {
                s.push_str(&format!(" Mopper keeps the {} of {}.", fmt_bytes(kept), f.personal[0].label.to_lowercase()));
            }
            s
        }
    }
}

// ------------------------------------------------------------ painting --

fn receipt(ui: &mut Ui, f: &Finding, kept: u64) {
    let (now, rec) = match f.action {
        Action::DeleteNow => (f.reclaimable(), 0),
        Action::Recycle => (0, f.reclaimable()),
    };
    ui.label(RichText::new("If you clean it").size(12.0).color(MIST));
    ui.add_space(4.0);
    // Permanent deletion is named before the click, not after (decision 24).
    for (k, v) in [("Deleted for good", now), ("To the Recycle Bin", rec), ("Kept", kept)] {
        receipt_line(ui, k, &fmt_bytes(v), false);
    }
    receipt_rule(ui);
    receipt_line(ui, "Total", &fmt_bytes(f.bytes), true);
    ui.add_space(6.0);
    let note = if f.cleanable() {
        "You can clean this now: tick it and use the button below."
    } else {
        "Cleaning this comes in a later build."
    };
    ui.add(egui::Label::new(RichText::new(note).size(12.0).color(MIST)).wrap());
}

/// The receipt after cleaning: what actually happened, next to what the
/// scan measured.
fn what_happened(ui: &mut Ui, o: &Result<Receipt, String>, letter: &str) {
    let r = match o {
        Ok(r) => r,
        Err(why) => {
            ui.label(RichText::new("Nothing was deleted").size(12.0).color(CAUTION));
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(why).size(12.0).color(FOAM)).wrap());
            return;
        }
    };
    if r.stopped {
        ui.label(RichText::new("Cleaning stopped partway").size(12.0).color(CAUTION));
    } else {
        ui.label(RichText::new("What happened").size(12.0).color(MIST));
    }
    ui.add_space(4.0);
    receipt_line(ui, &format!("Deleted · {}", files_text(r.deleted_files)), &fmt_bytes(r.deleted_bytes), true);
    // After a stop, what was left is unknown, so no "left" line is shown.
    if !r.stopped {
        receipt_line(ui, &format!("Left, in use · {}", r.in_use.len()), &fmt_bytes(r.in_use_bytes()), false);
    }
    for (label, v) in [("Left, Windows refused · ", &r.denied), ("Left, changed since the scan · ", &r.changed)] {
        if !v.is_empty() {
            receipt_line(ui, &format!("{label}{}", v.len()), &fmt_bytes(v.iter().map(|x| x.1).sum()), false);
        }
    }
    receipt_rule(ui);
    receipt_line(ui, "The scan measured", &fmt_bytes(r.measured), false);
    if let Some(g) = r.free_gained() {
        let v = if g >= 0 { format!("+{}", fmt_bytes(g as u64)) } else { format!("−{}", fmt_bytes(g.unsigned_abs())) };
        receipt_line(ui, &format!("{letter} free space"), &v, false);
    }
    ui.add_space(6.0);
    let mut notes: Vec<String> = Vec::new();
    if !r.in_use.is_empty() {
        notes.push("File Explorer or another program had some of these open, so they were left. They usually free up after a restart; then scan and clean again.".into());
    }
    if !r.denied.is_empty() {
        notes.push("Windows refused to delete some files. They may still be in use, protected by permissions, or already being deleted; Mopper can't tell which and doesn't change permissions.".into());
    }
    if !r.changed.is_empty() {
        notes.push("Some files were new, bigger, or no longer plain files when Mopper checked them, so they were left: Mopper never deletes more than it showed you. Scan again to include them.".into());
    }
    if r.free_gained().is_some_and(|g| (g - r.deleted_bytes as i64).unsigned_abs() > 64 * 1024 * 1024) {
        notes.push("Free space changed by a different amount than Mopper deleted, usually because other programs were writing to the drive at the same time.".into());
    }
    notes.extend(r.problems.iter().take(3).cloned());
    if r.problems.len() > 3 {
        notes.push(format!("…and {} more like these.", r.problems.len() - 3));
    }
    for n in notes {
        ui.add(egui::Label::new(RichText::new(n).size(12.0).color(MIST)).wrap());
        ui.add_space(4.0);
    }
}

fn files_text(n: u64) -> String {
    if n == 1 { "1 file".into() } else { format!("{} files", fmt_count(n)) }
}

/// The dock's result when the cleaner thread stopped partway: exactly what it
/// logged as deleted, and that Mopper doesn't know what happened after.
fn stopped_partway(drive: usize, done: &[(String, u64)]) -> Cleaned {
    let bytes: u64 = done.iter().map(|d| d.1).sum();
    Cleaned {
        drive,
        deleted: bytes,
        left_files: 0,
        problems: 0,
        refused: Some(format!(
            "Deleted before it stopped: {} ({}). Mopper can't tell what happened after that; scan again to see what's left.",
            files_text(done.len() as u64),
            fmt_bytes(bytes)
        )),
        stopped: true,
    }
}

/// The dock's two lines after cleaning: what happened first (decision 8).
fn result_lines(l: &Cleaned, letter: &str, free: u64) -> (String, String) {
    if let Some(why) = &l.refused {
        let head = if l.stopped {
            "Cleaning stopped partway".to_string()
        } else if l.deleted > 0 {
            format!("Freed {} on {letter}", fmt_bytes(l.deleted))
        } else {
            "Nothing was deleted".to_string()
        };
        return (head, why.clone());
    }
    let mut s2 = format!("{letter} now has {} free", fmt_bytes(free));
    if l.left_files > 0 {
        s2 = format!("{} file{} left · {s2}", l.left_files, if l.left_files == 1 { " was" } else { "s were" });
    }
    if l.problems > 0 {
        s2.push_str(" · some files couldn't be deleted, see the row");
    }
    (format!("Freed {} on {letter}", fmt_bytes(l.deleted)), s2)
}

/// Tests only: the dock's lines after the cleaner stopped partway.
#[cfg(test)]
pub(crate) fn dock_after_stop(done: &[(String, u64)]) -> (String, String) {
    result_lines(&stopped_partway(0, done), "C:", 0)
}

fn receipt_rule(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 7.0), Sense::hover());
    ui.painter().line_segment([Pos2::new(r.min.x, r.center().y), Pos2::new(r.max.x, r.center().y)], Stroke::new(1.0, SHORE));
}

fn receipt_line(ui: &mut Ui, k: &str, v: &str, strong: bool) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 22.0), Sense::hover());
    let p = ui.painter();
    p.text(Pos2::new(r.min.x, r.center().y), Align2::LEFT_CENTER, k, FontId::proportional(13.0), MIST);
    let font = if strong { FontId::new(13.0, semi()) } else { FontId::proportional(13.0) };
    p.text(Pos2::new(r.max.x, r.center().y), Align2::RIGHT_CENTER, v, font, FOAM);
}

/// Size, right-aligned on the fixed size column: never truncated, never moved.
fn size_text(p: &egui::Painter, row: Rect, text: &str, color: Color32) {
    p.text(Pos2::new(row.max.x - 40.0, row.center().y), Align2::RIGHT_CENTER, text, FontId::new(15.0, semi()), color);
}

fn disclosure(p: &egui::Painter, row: Rect, open: bool) {
    let c = Pos2::new(row.max.x - 22.0, row.center().y);
    let pts = if open {
        vec![c + Vec2::new(-4.0, -2.0), c + Vec2::new(4.0, -2.0), c + Vec2::new(0.0, 3.0)]
    } else {
        vec![c + Vec2::new(-2.0, -4.0), c + Vec2::new(3.0, 0.0), c + Vec2::new(-2.0, 4.0)]
    };
    p.add(Shape::convex_polygon(pts, MIST, Stroke::NONE));
}

/// 0 = empty, 1 = some, 2 = all. Neutral colours: selection is not confidence.
fn checkbox(p: &egui::Painter, r: Rect, state: u8) {
    match state {
        2 => {
            p.rect_filled(r, 4.0, FOAM);
            let s = Stroke::new(2.0, ABYSS);
            let c = r.center();
            p.line_segment([c + Vec2::new(-4.5, 0.0), c + Vec2::new(-1.5, 3.5)], s);
            p.line_segment([c + Vec2::new(-1.5, 3.5), c + Vec2::new(4.5, -3.5)], s);
        }
        1 => {
            p.rect_filled(r, 4.0, SHORE);
            p.rect_stroke(r, 4.0, Stroke::new(2.0, OUTLINE), egui::StrokeKind::Inside);
            p.line_segment([r.center() + Vec2::new(-4.0, 0.0), r.center() + Vec2::new(4.0, 0.0)], Stroke::new(2.0, FOAM));
        }
        _ => {
            p.rect_stroke(r, 4.0, Stroke::new(2.0, OUTLINE), egui::StrokeKind::Inside);
        }
    }
}

fn mini_tank(p: &egui::Painter, r: Rect, d: &DriveState) {
    let frac = 1.0 - d.info.free as f32 / d.info.total.max(1) as f32;
    let inner = r.shrink(2.0);
    p.rect_filled(Rect::from_min_max(Pos2::new(inner.min.x, inner.max.y - inner.height() * frac), inner.max), 2.0, WATER);
    p.rect_stroke(r, 3.0, Stroke::new(2.0, OUTLINE), egui::StrokeKind::Inside);
}

/// One line of the largest-folders list. Returns true when clicked.
fn folder_row(ui: &mut Ui, name: &str, bytes: u64, partial: bool, can_open: bool, open: bool, depth: usize) -> bool {
    let h = if depth == 0 { 30.0 } else { 24.0 };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), if can_open { Sense::click() } else { Sense::hover() });
    let p = ui.painter();
    if open && depth == 0 {
        p.rect_filled(rect, 6.0, CURRENT);
    } else if resp.hovered() && can_open {
        p.rect_filled(rect, 6.0, DEEP);
    }
    let x = rect.min.x + 6.0 + 10.0 * depth as f32;
    if can_open {
        let c = Pos2::new(x + 4.0, rect.center().y);
        let pts = if open {
            vec![c + Vec2::new(-3.5, -2.0), c + Vec2::new(3.5, -2.0), c + Vec2::new(0.0, 2.5)]
        } else {
            vec![c + Vec2::new(-1.5, -3.5), c + Vec2::new(2.5, 0.0), c + Vec2::new(-1.5, 3.5)]
        };
        p.add(Shape::convex_polygon(pts, MIST, Stroke::NONE));
    }
    let size = format!("{}{}", if partial { "≥ " } else { "" }, fmt_bytes(bytes));
    let fs = if depth == 0 { 13.0 } else { 12.0 };
    let sg = p.layout_no_wrap(size, FontId::proportional(fs), MIST);
    let name_x = x + 16.0;
    let name_w = rect.max.x - 6.0 - sg.size().x - 8.0 - name_x;
    let font_color = if depth == 0 { FOAM } else { FOAM.gamma_multiply(0.92) };
    let ng = trunc(p, name, fs, font_color, name_w.max(20.0), open && depth == 0);
    let cut = ng.elided;
    p.galley(Pos2::new(name_x, rect.center().y - ng.size().y / 2.0), ng, font_color);
    p.galley(Pos2::new(rect.max.x - 6.0 - sg.size().x, rect.center().y - sg.size().y / 2.0), sg, MIST);
    let resp = if cut { resp.on_hover_text(name) } else { resp };
    resp.clicked()
}

fn legend(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 16.0), Sense::hover());
    let p = ui.painter();
    let y = r.center().y;
    p.line_segment([Pos2::new(r.min.x, y), Pos2::new(r.min.x + 14.0, y)], Stroke::new(2.0, FOAM));
    let g = p.layout_no_wrap("now".into(), FontId::proportional(12.0), MIST);
    let w = g.size().x;
    p.galley(Pos2::new(r.min.x + 20.0, y - g.size().y / 2.0), g, MIST);
    let x = r.min.x + 20.0 + w + 14.0;
    p.extend(Shape::dashed_line(&[Pos2::new(x, y), Pos2::new(x + 14.0, y)], Stroke::new(2.0, SHALLOWS), 4.0, 3.0));
    p.text(Pos2::new(x + 20.0, y), Align2::LEFT_CENTER, "after selection", FontId::proportional(12.0), MIST);
}

fn hline(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(r, 0.0, SHORE);
}

fn note_row(ui: &mut Ui, text: &str) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::hover());
    ui.painter().text(Pos2::new(r.min.x + 50.0, r.center().y), Align2::LEFT_CENTER, text, FontId::proportional(13.0), MIST);
}

fn small_note(ui: &mut Ui, text: &str, indent: f32) {
    ui.horizontal(|ui| {
        ui.add_space(indent);
        ui.label(RichText::new(text).size(12.0).color(MIST));
    });
}

fn small_wrapped(ui: &mut Ui, text: &str, indent: f32) -> egui::Response {
    let r = ui
        .horizontal_top(|ui| {
            ui.add_space(indent);
            ui.add(egui::Label::new(RichText::new(text).size(12.0).color(MIST)).wrap().sense(Sense::hover()))
        })
        .inner;
    ui.add_space(2.0);
    r
}

fn bullet(ui: &mut Ui, text: &str) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(RichText::new("·").size(13.0).color(MIST));
        ui.add(egui::Label::new(RichText::new(text).size(13.0).color(MIST)).wrap());
    });
}

fn link(ui: &mut Ui, text: &str, size: f32) -> bool {
    link_color(ui, text, size, SHALLOWS)
}

fn link_color(ui: &mut Ui, text: &str, size: f32, color: Color32) -> bool {
    let r = ui.add(egui::Label::new(RichText::new(text).size(size).color(color)).sense(Sense::click()));
    if r.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    r.clicked()
}

fn chip(ui: &mut Ui, text: &str, on: bool) -> bool {
    let g = ui.painter().layout_no_wrap(text.into(), FontId::proportional(13.0), if on { FOAM } else { MIST });
    let (r, resp) = ui.allocate_exact_size(g.size() + Vec2::new(24.0, 12.0), Sense::click());
    let p = ui.painter();
    p.rect_stroke(r, r.height() / 2.0, Stroke::new(1.0, if on { OUTLINE } else { SHORE }), egui::StrokeKind::Inside);
    p.galley(r.center() - g.size() / 2.0, g, FOAM);
    resp.clicked()
}

fn two_tone(a: &str, b: &str, size_a: f32, size_b: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.append(a, 0.0, TextFormat { font_id: FontId::proportional(size_a), color: FOAM, ..Default::default() });
    job.append(b, 0.0, TextFormat { font_id: FontId::proportional(size_b), color: MIST, ..Default::default() });
    job
}

/// Single-line text, cut with "…" to fit `max_w`.
fn trunc(p: &egui::Painter, text: &str, size: f32, color: Color32, max_w: f32, strong: bool) -> Arc<egui::Galley> {
    let family = if strong { semi() } else { FontFamily::Proportional };
    let mut job = LayoutJob::single_section(text.to_string(), TextFormat { font_id: FontId::new(size, family), color, ..Default::default() });
    job.wrap.max_width = max_w;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job)
}

fn node_at<'a>(root: &'a DirNode, path: &[String]) -> Option<&'a DirNode> {
    let mut n = root;
    for c in path {
        n = n.child(c)?;
    }
    Some(n)
}

fn kind_name(k: DriveKind) -> &'static str {
    match k {
        DriveKind::Internal => "Internal drive",
        DriveKind::Removable => "USB drive",
        DriveKind::Network => "Network drive",
        DriveKind::Other => "Drive",
    }
}

fn setup_style(ctx: &egui::Context) {
    ctx.set_theme(egui::ThemePreference::Dark);
    // Windows' own UI font when available: native look, no bundled font.
    let mut fonts = FontDefinitions::default();
    let fonts_dir = std::env::var_os("SystemRoot").map(|w| PathBuf::from(w).join("Fonts"));
    let mut load = |file: &str, key: &str| -> bool {
        let Some(dir) = &fonts_dir else { return false };
        match std::fs::read(dir.join(file)) {
            Ok(bytes) => {
                fonts.font_data.insert(key.into(), Arc::new(FontData::from_owned(bytes)));
                true
            }
            Err(_) => false,
        }
    };
    let regular = load("segoeui.ttf", "segoe");
    let semibold = load("seguisb.ttf", "segoe-semi");
    let mut prop = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    if regular {
        prop.insert(0, "segoe".into());
    }
    let mut semi_list = prop.clone();
    if semibold {
        semi_list.insert(0, "segoe-semi".into());
    }
    fonts.families.insert(FontFamily::Proportional, prop);
    fonts.families.insert(semi(), semi_list);
    ctx.set_fonts(fonts);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 4.0);
        s.spacing.scroll = egui::style::ScrollStyle::solid();
        s.visuals.panel_fill = ABYSS;
        s.visuals.window_fill = DEEP;
        s.visuals.extreme_bg_color = DEEP;
        s.visuals.hyperlink_color = SHALLOWS;
        s.visuals.selection.bg_fill = WATER;
        s.visuals.widgets.noninteractive.fg_stroke.color = FOAM;
        s.visuals.widgets.inactive.bg_fill = SHORE;
        s.visuals.widgets.hovered.bg_fill = OUTLINE;
        s.visuals.widgets.active.bg_fill = OUTLINE;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clean::tests::{dont_stop, listing, rel, scanned, setup, stop_after};
    use crate::scanner::Progress;
    use std::sync::atomic::AtomicBool;

    /// The window's state without eframe: one internal drive at `root`
    /// holding `f`, ticked, as after a scan.
    fn app_with(dirs: KnownDirs, root: PathBuf, f: Finding) -> MopperApp {
        let (mut app, _events) = bare_app(dirs);
        app.drives.push(DriveState { info: test_drive(&root), tree: DirNode::default(), root_files: vec![], status: DriveStatus::Done(0.0) });
        app.order[f.group as usize].push(0);
        app.checked.push(true);
        app.outcome.push(None);
        app.findings.push(f);
        app
    }

    /// The window's state with no drives yet, and the sender the scanner
    /// thread would use.
    fn bare_app(dirs: KnownDirs) -> (MopperApp, std::sync::mpsc::Sender<ScanEvent>) {
        let (events_tx, events) = std::sync::mpsc::channel();
        let (commands, _commands_rx) = std::sync::mpsc::channel();
        let scan = Scan { events, commands, cancel: Arc::new(AtomicBool::new(false)), progress: Arc::new(Progress::default()) };
        (MopperApp::with(scan, dirs), events_tx)
    }

    fn test_drive(root: &std::path::Path) -> Drive {
        Drive { root: root.into(), label: "Test".into(), kind: DriveKind::Internal, total: 1 << 30, free: 1 << 20, recycle_bin: 0, bus: None, hotplug: None }
    }

    /// AppData redirected to a share with no drive letter: the scanner says
    /// so before reading anything, and both layouts of the window show it
    /// next to the drives.
    #[test]
    fn the_window_names_folders_on_no_listed_drive() {
        let share = PathBuf::from(r"\\fileserver\profiles\zzq\AppData\Roaming");
        let dirs = KnownDirs { appdata: Some(share.clone()), local_appdata: Some(r"C:\Users\zzq\AppData\Local".into()), ..Default::default() };
        let (mut cx, rx) = crate::scanner::tests::ctx(dirs.clone());
        let drives = vec![test_drive(std::path::Path::new(r"C:\"))];
        crate::scanner::before_consent(&mut cx, &drives);
        let sent: Vec<ScanEvent> = rx.try_iter().collect();
        eprintln!("UNLISTED: scanner sent {sent:?}; known folders it will read: {:?}", cx.dirs);
        let (mut app, tx) = bare_app(dirs);
        tx.send(ScanEvent::Drives(drives)).unwrap();
        sent.into_iter().for_each(|e| tx.send(e).unwrap());
        app.drain_events();
        let wide = painted(|ui| app.left_column(ui, &mut Clicks::default()));
        let narrow = painted(|ui| app.narrow_strip(ui, &mut Clicks::default()));
        eprintln!("UNLISTED: wide layout: {wide:?}");
        eprintln!("UNLISTED: narrow layout: {narrow:?}");
        assert!(cx.dirs.appdata.is_none(), "the share is never read");
        for t in [&wide, &narrow] {
            assert!(t.iter().any(|s| s == r"Not counted: AppData\Roaming"), "{t:?}");
            assert!(t.iter().any(|s| s == r"It's at \\fileserver\profiles\zzq\AppData\Roaming."), "{t:?}");
            assert!(t.iter().any(|s| s.starts_with("That isn't on any drive listed here")), "{t:?}");
        }
        // Nothing to say when every known folder is on a listed drive.
        let (mut quiet, tx) = bare_app(KnownDirs::default());
        tx.send(ScanEvent::Drives(vec![test_drive(std::path::Path::new(r"C:\"))])).unwrap();
        quiet.drain_events();
        assert!(!painted(|ui| quiet.left_column(ui, &mut Clicks::default())).iter().any(|s| s.starts_with("Not counted")));
    }

    /// Every piece of text egui would paint for `draw`, in order.
    fn painted(draw: impl FnMut(&mut Ui)) -> Vec<String> {
        fn texts(s: &egui::Shape, out: &mut Vec<String>) {
            match s {
                egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
                _ => {}
            }
        }
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 1200.0))), ..Default::default() };
        let mut out = ctx.run_ui(input, draw);
        // No renderer here to upload the font textures to.
        out.textures_delta.clear();
        let mut v = Vec::new();
        out.shapes.iter().for_each(|c| texts(&c.shape, &mut v));
        v
    }

    /// The window's own path when the cleaner thread panics after its first
    /// deletion: the Clean click starts the real thread, the frame loop's
    /// join sees the panic, and the dock, row and receipt are painted by
    /// egui. They must say what was deleted, untick the row, and not offer
    /// to clean the stale numbers again.
    #[test]
    fn the_window_reports_a_cleaner_that_stopped_partway() {
        let (base, dirs, ex) = setup("ui-stop");
        for n in ["thumbcache_16.db", "thumbcache_32.db", "thumbcache_48.db"] {
            fs_write(&ex.join(n), 100);
        }
        let f = scanned(vec![ex.clone()]);
        let mut app = app_with(dirs, base.clone(), f);
        let before = painted(|ui| app.dock(ui, &mut Clicks::default()));
        stop_after(&ex, 1);
        app.start_cleaning();
        let start = Instant::now();
        while !matches!(&app.clean_state, CleanState::Running(h, _) if h.is_finished()) {
            assert!(start.elapsed() < Duration::from_secs(30), "cleaner never finished");
            std::thread::sleep(Duration::from_millis(10));
        }
        app.finish_cleaning();
        dont_stop(&ex);
        let on_disk = listing(&ex);
        let dock = painted(|ui| app.dock(ui, &mut Clicks::default()));
        let row = row_line(&app.findings[0], app.outcome[0].as_ref());
        let receipt = painted(|ui| what_happened(ui, app.outcome[0].as_ref().unwrap(), "C:"));
        let f = &app.findings[0];
        eprintln!("UI STOP: build: {}; folder {}", if cfg!(debug_assertions) { "debug" } else { "release" }, rel(&ex));
        eprintln!("UI STOP: dock before: {before:?}");
        eprintln!("UI STOP: dock after: {dock:?}");
        eprintln!("UI STOP: row: {row:?}; ticked: {}; finding now {} B, {} file(s), seen {:?}", app.checked[0], f.bytes, f.files, f.seen);
        eprintln!("UI STOP: receipt: {receipt:?}");
        eprintln!("UI STOP: on disk {on_disk:?}");
        assert!(before.iter().any(|t| t == "Clean 300 B now"), "{before:?}");
        assert_eq!(on_disk.len(), 2);
        assert!(dock.iter().any(|t| t == "Cleaning stopped partway"), "{dock:?}");
        assert!(dock.iter().any(|t| t.starts_with("Deleted before it stopped: 1 file (100 B).")), "{dock:?}");
        assert!(dock.iter().any(|t| t == "Nothing selected"), "the stale row must not stay ticked: {dock:?}");
        assert!(!app.checked[0]);
        assert_eq!(row, "Stopped partway: 100 B deleted. Open for why.");
        assert_eq!((f.bytes, f.files, f.seen.len()), (200, 2, 2));
        assert!(f.seen.iter().all(|s| on_disk.iter().any(|d| d.0 == s.0)), "seen = what is still on disk");
        assert!(receipt.iter().any(|t| t == "Cleaning stopped partway"), "{receipt:?}");
        assert!(receipt.iter().any(|t| t.starts_with("Cleaning stopped partway. Above is what Mopper logged")), "{receipt:?}");
        assert!(!receipt.iter().any(|t| t.starts_with("Left, in use")), "nothing is claimed about what was left: {receipt:?}");
        std::fs::remove_dir_all(&base).unwrap();
    }

    fn fs_write(p: &std::path::Path, len: usize) {
        std::fs::write(p, vec![0u8; len]).unwrap();
    }
}
