//! The Mopper window.
//!
//! Layout: drives and the two overview groups on the left (decision 4A, 12C),
//! the inspector on the right. The inspector always shows the consequence
//! first and the evidence second (decision 8).

use crate::knowledge::{self, Verdict};
use crate::model::*;
use crate::platform::{self, is_within, InstalledApp, KnownDirs};
use crate::scanner::{Command, Scan};
use eframe::egui::{
    self, text::LayoutJob, Align, Align2, Color32, CornerRadius, FontData, FontDefinitions,
    FontFamily, FontId, Frame, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, TextFormat,
    Ui, Vec2,
};
use std::path::PathBuf;

use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

// ------------------------------------------------------------- palette --

// iOS system colours (light appearance): grouped background, white inset
// cards, hairline separators, and the standard tint colours.
const BG: Color32 = Color32::from_rgb(0xF2, 0xF2, 0xF7);
const CARD: Color32 = Color32::WHITE;
const BORDER: Color32 = Color32::from_rgb(0xE5, 0xE5, 0xEA);
const TEXT: Color32 = Color32::from_rgb(0x1C, 0x1C, 0x1E);
const WEAK: Color32 = Color32::from_rgb(0x6C, 0x6C, 0x70);
const FAINT: Color32 = Color32::from_rgb(0xA1, 0xA1, 0xA6);
const CHEVRON: Color32 = Color32::from_rgb(0xC4, 0xC4, 0xC7);
const TRACK: Color32 = Color32::from_rgb(0xE9, 0xE9, 0xEE);
const HOVER: Color32 = Color32::from_rgb(0xF5, 0xF5, 0xF8);
const ACCENT: Color32 = Color32::from_rgb(0x00, 0x7A, 0xFF);
const ACCENT_BG: Color32 = Color32::from_rgb(0xE8, 0xF1, 0xFF);
const GREEN: Color32 = Color32::from_rgb(0x34, 0xC7, 0x59);
const GREEN_TEXT: Color32 = Color32::from_rgb(0x24, 0x8A, 0x3D);
const GREEN_BG: Color32 = Color32::from_rgb(0xE6, 0xF7, 0xEA);
const AMBER: Color32 = Color32::from_rgb(0xFF, 0x95, 0x00);
const AMBER_TEXT: Color32 = Color32::from_rgb(0xC9, 0x34, 0x00);
const AMBER_BG: Color32 = Color32::from_rgb(0xFF, 0xF3, 0xE0);
const RED: Color32 = Color32::from_rgb(0xD7, 0x00, 0x15);
const RED_BG: Color32 = Color32::from_rgb(0xFF, 0xEB, 0xEA);
const INDIGO: Color32 = Color32::from_rgb(0x58, 0x56, 0xD6);
const INDIGO_BG: Color32 = Color32::from_rgb(0xEE, 0xEE, 0xFC);
const USED: Color32 = Color32::from_rgb(0xC7, 0xC7, 0xCC);

fn group_color(g: Group) -> Color32 {
    match g {
        Group::CachesTemp => GREEN,
        Group::Leftovers => AMBER,
    }
}

fn verdict_colors(v: Verdict) -> (Color32, Color32) {
    match v {
        Verdict::Keep => (RED, RED_BG),
        Verdict::Personal => (INDIGO, INDIGO_BG),
        Verdict::AppData => (ACCENT, ACCENT_BG),
        Verdict::Review => (AMBER_TEXT, AMBER_BG),
    }
}

// --------------------------------------------------------------- state --

#[derive(Clone, Copy, PartialEq)]
enum DriveStatus {
    NotScanned,
    Queued,
    Scanning,
    Done(f32),
}

struct DriveState {
    info: Drive,
    tree: DirNode,
    status: DriveStatus,
}

#[derive(Clone, PartialEq)]
enum Sel {
    Finding(usize),
    Folder { drive: usize, path: Vec<String> },
    File { drive: usize, path: Vec<String>, bytes: u64 },
}

pub struct MopperApp {
    scan: Scan,
    dirs: KnownDirs,
    drives: Vec<DriveState>,
    findings: Vec<Finding>,
    checked: Vec<bool>,
    /// Row order per group. Append-only while scanning, so rows never jump
    /// (decision 12C); re-sorted only when you click "Sort by size".
    order: [Vec<usize>; 2],
    expanded: [bool; 2],
    apps: Vec<InstalledApp>,
    apps_loaded: bool,
    phase: String,
    auto_done: bool,
    first_finding: Option<Duration>,
    sel: Option<Sel>,
    explore_drive: usize,
    explore_path: Vec<String>,
    mem: u64,
    mem_checked: Instant,
}

impl MopperApp {
    pub fn new(cc: &eframe::CreationContext<'_>, scan: Scan) -> Self {
        setup_style(&cc.egui_ctx);
        let _ = crate::UI_CTX.set(cc.egui_ctx.clone());
        MopperApp {
            scan,
            dirs: KnownDirs::from_env(),
            drives: vec![],
            findings: vec![],
            checked: vec![],
            order: [vec![], vec![]],
            expanded: [true, true],
            apps: vec![],
            apps_loaded: false,
            phase: "Starting".into(),
            auto_done: false,
            first_finding: None,
            sel: None,
            explore_drive: 0,
            explore_path: vec![],
            mem: platform::memory_used(),
            mem_checked: Instant::now(),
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
                            info,
                        })
                        .collect();
                }
                ScanEvent::Phase(p) => self.phase = p,
                ScanEvent::Finding(f) => {
                    if self.first_finding.is_none() {
                        self.first_finding = crate::STARTED.get().map(|s| s.elapsed());
                    }
                    let g = f.group as usize;
                    self.checked.push(f.default_selected());
                    self.order[g].push(self.findings.len());
                    self.findings.push(f);
                }
                ScanEvent::InstalledApps(a) => {
                    self.apps = a;
                    self.apps_loaded = true;
                }
                ScanEvent::DriveRootFiles { drive, files, bytes } => {
                    if let Some(d) = self.drives.get_mut(drive) {
                        d.status = DriveStatus::Scanning;
                        d.tree.bytes += bytes;
                        d.tree.files += files.len() as u64;
                        d.tree.other_bytes += bytes;
                        d.tree.big_files = files.into_iter().filter(|f| f.1 >= 1 << 20).collect();
                    }
                }
                ScanEvent::DriveChild { drive, node } => {
                    if let Some(d) = self.drives.get_mut(drive) {
                        d.tree.bytes += node.bytes;
                        d.tree.files += node.files;
                        d.tree.cloud_bytes += node.cloud_bytes;
                        d.tree.children.push(node);
                        d.tree.children.sort_by(|a, b| b.bytes.cmp(&a.bytes));
                    }
                }
                ScanEvent::DriveDone { drive, seconds } => {
                    if let Some(d) = self.drives.get_mut(drive) {
                        d.status = DriveStatus::Done(seconds);
                    }
                }
                ScanEvent::Done => {
                    self.auto_done = true;
                    self.phase = "Scan complete".into();
                }
            }
        }
    }

    fn scanning(&self) -> bool {
        !self.auto_done || self.drives.iter().any(|d| d.status == DriveStatus::Scanning)
    }

    fn group_total(&self, g: Group) -> u64 {
        self.order[g as usize].iter().map(|&i| self.findings[i].reclaimable()).sum()
    }
}

impl eframe::App for MopperApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.drain_events();
        if self.mem_checked.elapsed() > Duration::from_millis(1000) {
            self.mem = platform::memory_used();
            self.mem_checked = Instant::now();
        }
        if self.scanning() {
            // Live counters; ~8 fps is plenty and keeps Mopper's own CPU low.
            ui.ctx().request_repaint_after(Duration::from_millis(125));
        }

        egui::Panel::top("top")
            .resizable(false)
            .frame(Frame::new().fill(CARD).inner_margin(Margin::symmetric(20, 10)).stroke(Stroke::new(1.0, BORDER)))
            .show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("footer")
            .resizable(false)
            .frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(24, 7)))
            .show(ui, |ui| self.footer(ui));
        egui::Panel::right("inspector")
            .resizable(true)
            .default_size(420.0)
            .min_size(340.0)
            .max_size(640.0)
            .frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(18, 20)).stroke(Stroke::new(1.0, BORDER)))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("insp").auto_shrink([false, false]).show(ui, |ui| self.inspector(ui));
            });
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(24, 18)))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("main").auto_shrink([false, false]).show(ui, |ui| {
                    ui.label(RichText::new("Storage").size(30.0).strong().color(TEXT));
                    ui.add_space(10.0);
                    self.drives_row(ui);
                    ui.add_space(22.0);
                    self.group_card(ui, Group::CachesTemp);
                    self.group_card(ui, Group::Leftovers);
                    self.action_bar(ui);
                    ui.add_space(26.0);
                    self.explorer(ui);
                });
            });
    }
}

// ------------------------------------------------------------ sections --

impl MopperApp {
    fn top_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            logo(ui);
            ui.add_space(4.0);
            ui.label(RichText::new("Mopper").size(17.0).strong().color(TEXT));
            ui.add_space(16.0);
            if self.scanning() {
                ui.add(egui::Spinner::new().size(13.0).color(FAINT));
            } else {
                let (r, _) = ui.allocate_exact_size(Vec2::new(14.0, 14.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 5.0, GREEN);
            }
            let mut status = self.phase.clone();
            if self.scan.progress.drive.load(Relaxed) != usize::MAX {
                let c = &self.scan.progress.counters;
                status = format!("{status} · {} files · {}", fmt_count(c.files.load(Relaxed)), fmt_bytes(c.bytes.load(Relaxed)));
            }
            ui.label(RichText::new(status).size(13.0).color(WEAK));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                pill(ui, "Read-only preview", ACCENT, ACCENT_BG)
                    .on_hover_text("This build only reads your drives. It never deletes, moves or changes anything.");
            });
        });
    }

    fn footer(&mut self, ui: &mut Ui) {
        let mut parts = vec![];
        match self.first_finding {
            Some(t) => parts.push(format!("First finding in {:.2} s", t.as_secs_f32())),
            None => parts.push("Waiting for the first finding…".into()),
        }
        for d in &self.drives {
            if let DriveStatus::Done(s) = d.status {
                parts.push(format!("{} scanned in {:.1} s ({} files)", drive_letter(&d.info), s, fmt_count(d.tree.files)));
            }
        }
        parts.push(format!("Mopper is using {} of memory", fmt_bytes(self.mem)));
        ui.label(RichText::new(parts.join("   ·   ")).size(11.5).color(FAINT));
    }

    fn drives_row(&mut self, ui: &mut Ui) {
        let mut scan_req = None;
        let cleanable = self.group_total(Group::CachesTemp) + self.group_total(Group::Leftovers);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(14.0, 14.0);
            for (i, d) in self.drives.iter().enumerate() {
                card().inner_margin(Margin::same(16)).show(ui, |ui| {
                    ui.set_width(300.0);
                    ui.horizontal(|ui| {
                        let g = trunc(ui.painter(), &drive_letter(&d.info), 17.0, TEXT, 120.0);
                        let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
                        ui.painter().galley(r.min, g, TEXT);
                        let kind = match d.info.kind {
                            DriveKind::Internal => "Internal",
                            DriveKind::Removable => "USB",
                            DriveKind::Network => "Network",
                            DriveKind::Other => "",
                        };
                        let label = if d.info.label.is_empty() { kind.to_string() } else { format!("{} · {kind}", d.info.label) };
                        ui.label(RichText::new(label).size(12.5).color(WEAK));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| match d.status {
                            DriveStatus::NotScanned => {
                                let b = egui::Button::new(RichText::new("Scan").color(ACCENT).strong()).fill(ACCENT_BG).corner_radius(14.0);
                                if ui.add(b).on_hover_text("USB and network drives are scanned only when you ask.").clicked() {
                                    scan_req = Some(i);
                                }
                            }
                            DriveStatus::Queued => {
                                ui.label(RichText::new("Up next").size(12.0).color(FAINT));
                            }
                            DriveStatus::Scanning => {
                                ui.add(egui::Spinner::new().size(12.0).color(FAINT));
                            }
                            DriveStatus::Done(_) => {
                                ui.label(RichText::new("Scanned").size(12.0).color(GREEN_TEXT));
                            }
                        });
                    });
                    ui.add_space(2.0);
                    let used = d.info.total.saturating_sub(d.info.free);
                    ui.label(RichText::new(format!("{} of {} used", fmt_bytes(used), fmt_bytes(d.info.total))).size(13.0).color(WEAK));
                    ui.add_space(8.0);
                    // iPhone-Storage style bar: cleanable share in green at the end of "used".
                    let total = d.info.total.max(1);
                    let clean = if i == 0 { cleanable.min(used) } else { 0 };
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 8.0), Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(rect, 4.0, TRACK);
                    let used_w = rect.width() * used as f32 / total as f32;
                    p.rect_filled(Rect::from_min_size(rect.min, Vec2::new(used_w, rect.height())), 4.0, USED);
                    if clean > 0 {
                        let cw = (rect.width() * clean as f32 / total as f32).max(4.0);
                        p.rect_filled(Rect::from_min_size(Pos2::new(rect.min.x + used_w - cw, rect.min.y), Vec2::new(cw, rect.height())), 4.0, GREEN);
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        dot_label(ui, USED, "Used");
                        if clean > 0 {
                            dot_label(ui, GREEN, &format!("Cleanable {}", fmt_bytes(clean)));
                        }
                        dot_label(ui, TRACK, &format!("Free {}", fmt_bytes(d.info.free)));
                    });
                    if d.info.recycle_bin > 0 {
                        ui.label(RichText::new(format!("Recycle Bin holds {}", fmt_bytes(d.info.recycle_bin))).size(12.0).color(FAINT));
                    }
                });
            }
        });
        if let Some(i) = scan_req {
            if let Some(d) = self.drives.get_mut(i) {
                d.status = DriveStatus::Queued;
            }
            let _ = self.scan.commands.send(Command::ScanDrive(i));
            self.explore_drive = i;
            self.explore_path.clear();
        }
    }

    fn group_card(&mut self, ui: &mut Ui, g: Group) {
        let gi = g as usize;
        let (title, subtitle, header) = match g {
            Group::CachesTemp => ("Caches & temporary files", "Apps rebuild these on their own", "Recommended"),
            Group::Leftovers => ("App leftovers", "Match no installed app · review first", "Review"),
        };
        let total = self.group_total(g);
        let count = self.order[gi].len();
        section(ui, header);
        card().inner_margin(Margin::symmetric(0, 4)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Header row: icon tile, title, live total, disclosure chevron.
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 56.0), Sense::click());
            let open = self.expanded[gi];
            if resp.hovered() {
                ui.painter().rect_filled(rect.shrink2(Vec2::new(4.0, 0.0)), 8.0, HOVER);
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let p = ui.painter().clone();
            icon_tile(&p, Pos2::new(rect.min.x + 31.0, rect.center().y), group_color(g), g);
            p.text(Pos2::new(rect.min.x + 58.0, rect.min.y + 18.0), Align2::LEFT_CENTER, title, FontId::proportional(16.0), TEXT);
            let sub = if count == 0 && self.scanning() { "Looking…".to_string() } else { format!("{subtitle} · {count} found") };
            p.text(Pos2::new(rect.min.x + 58.0, rect.min.y + 38.0), Align2::LEFT_CENTER, sub, FontId::proportional(12.5), WEAK);
            p.text(Pos2::new(rect.max.x - 40.0, rect.center().y), Align2::RIGHT_CENTER, fmt_bytes(total), FontId::proportional(18.0), TEXT);
            // Disclosure chevron rotates when open, like iOS.
            let c = Pos2::new(rect.max.x - 22.0, rect.center().y);
            let t = ui.ctx().animate_bool(ui.scope_id().with(("open", gi)), open);
            let rot = |v: Vec2| Vec2::new(v.x * (1.0 - t) - v.y * t, v.x * t + v.y * (1.0 - t));
            let s = Stroke::new(2.0, CHEVRON);
            p.line_segment([c + rot(Vec2::new(-2.5, -5.0)), c + rot(Vec2::new(2.5, 0.0))], s);
            p.line_segment([c + rot(Vec2::new(2.5, 0.0)), c + rot(Vec2::new(-2.5, 5.0))], s);
            if resp.clicked() {
                self.expanded[gi] = !open;
            }
            if !open || count == 0 {
                return;
            }
            hairline(ui, rect, 58.0);
            let max = self.order[gi].iter().map(|&i| self.findings[i].reclaimable()).max().unwrap_or(1).max(1);
            let order = self.order[gi].clone();
            for (n, idx) in order.iter().enumerate() {
                self.finding_row(ui, *idx, max, n + 1 == order.len());
            }
            ui.horizontal(|ui| {
                ui.add_space(52.0);
                if ui.add(egui::Button::new(RichText::new("Sort by size").size(12.5).color(ACCENT)).frame(false)).clicked() {
                    let f = &self.findings;
                    self.order[gi].sort_by(|&a, &b| f[b].reclaimable().cmp(&f[a].reclaimable()));
                }
            });
        });
        ui.add_space(18.0);
    }

    fn finding_row(&mut self, ui: &mut Ui, idx: usize, max: u64, last: bool) {
        let f = &self.findings[idx];
        let selected = self.sel == Some(Sel::Finding(idx));
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 50.0), Sense::click());
        let p = ui.painter().clone();
        if selected {
            p.rect_filled(rect.shrink2(Vec2::new(4.0, 1.0)), 8.0, ACCENT_BG);
        } else if resp.hovered() {
            p.rect_filled(rect.shrink2(Vec2::new(4.0, 1.0)), 8.0, HOVER);
        }
        let size_w = 80.0;
        let bar_w = 80.0;
        let text_x = rect.min.x + 58.0;
        let text_w = (rect.max.x - size_w - bar_w - 52.0 - text_x).max(60.0);
        p.galley(Pos2::new(text_x, rect.min.y + 7.0), trunc(&p, &f.title, 14.5, TEXT, text_w), TEXT);
        let mut sub = if f.confidence == Confidence::Possible { format!("Last changed {}", fmt_age(f.newest)) } else { f.app.clone() };
        if !f.personal.is_empty() {
            let kept: u64 = f.personal.iter().map(|p| p.bytes).sum();
            sub.push_str(&format!(" · keeps {} of personal data", fmt_bytes(kept)));
        }
        p.galley(Pos2::new(text_x, rect.min.y + 27.0), trunc(&p, &sub, 12.5, WEAK, text_w), WEAK);
        let bar = Rect::from_min_size(Pos2::new(rect.max.x - size_w - bar_w - 40.0, rect.center().y - 2.5), Vec2::new(bar_w, 5.0));
        p.rect_filled(bar, 2.5, TRACK);
        let frac = (f.reclaimable() as f32 / max as f32).clamp(0.03, 1.0);
        p.rect_filled(Rect::from_min_size(bar.min, Vec2::new(bar_w * frac, 5.0)), 2.5, group_color(f.group));
        p.text(Pos2::new(rect.max.x - 36.0, rect.center().y), Align2::RIGHT_CENTER, fmt_bytes(f.reclaimable()), FontId::proportional(14.0), WEAK);
        chevron(&p, Pos2::new(rect.max.x - 20.0, rect.center().y));
        if !last {
            hairline(ui, rect, 58.0);
        }
        let mut c = self.checked[idx];
        let cb = check_circle(ui, Pos2::new(rect.min.x + 31.0, rect.center().y), &mut c, ui.scope_id().with(("check", idx)));
        self.checked[idx] = c;
        if resp.clicked() && !cb.clicked() {
            self.sel = Some(Sel::Finding(idx));
        }
    }

    fn action_bar(&mut self, ui: &mut Ui) {
        let (mut now, mut recycle, mut n) = (0u64, 0u64, 0usize);
        for (i, f) in self.findings.iter().enumerate() {
            if self.checked[i] {
                n += 1;
                match f.action {
                    Action::DeleteNow => now += f.reclaimable(),
                    Action::Recycle => recycle += f.reclaimable(),
                }
            }
        }
        let mut label = vec![];
        if now > 0 {
            label.push(format!("Free {} now", fmt_bytes(now)));
        }
        if recycle > 0 {
            label.push(format!("Recycle {}", fmt_bytes(recycle)));
        }
        if label.is_empty() {
            label.push("Remove selected".into());
        }
        ui.vertical_centered(|ui| {
            let b = egui::Button::new(RichText::new(label.join("  ·  ")).size(15.0).color(Color32::WHITE).strong())
                .fill(ACCENT)
                .corner_radius(22.0)
                .min_size(Vec2::new(ui.available_width().min(460.0), 46.0));
            ui.add_enabled(false, b).on_disabled_hover_text(
                "Verified caches would be deleted right away; everything else would go to the Recycle Bin. Disabled in this read-only preview.",
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!("{n} selected. Cleanup arrives in the next build — this preview only reads your drives."))
                    .size(12.0)
                    .color(WEAK),
            );
        });
    }

    fn explorer(&mut self, ui: &mut Ui) {
        if self.drives.is_empty() {
            return;
        }
        let di = self.explore_drive.min(self.drives.len() - 1);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Explore").size(22.0).strong().color(TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let scanned: Vec<usize> = (0..self.drives.len()).filter(|&i| self.drives[i].status != DriveStatus::NotScanned).collect();
                if scanned.len() > 1 {
                    let names: Vec<String> = scanned.iter().map(|&i| drive_letter(&self.drives[i].info)).collect();
                    let cur = scanned.iter().position(|&i| i == di).unwrap_or(0);
                    if let Some(k) = segmented(ui, &names, cur) {
                        self.explore_drive = scanned[k];
                        self.explore_path.clear();
                    }
                }
            });
        });
        ui.add_space(8.0);
        let drive = &self.drives[di];
        // Breadcrumb, like a navigation path.
        let mut go_to: Option<usize> = None;
        ui.horizontal_wrapped(|ui| {
            ui.add_space(16.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            if ui.link(RichText::new(drive_letter(&drive.info)).color(ACCENT)).clicked() {
                go_to = Some(0);
            }
            for (i, c) in self.explore_path.iter().enumerate() {
                ui.label(RichText::new("›").color(FAINT));
                if ui.link(RichText::new(c).color(ACCENT)).clicked() {
                    go_to = Some(i + 1);
                }
            }
            if matches!(drive.status, DriveStatus::Scanning | DriveStatus::Queued) {
                ui.label(RichText::new("  ·  still scanning, sizes are growing").size(12.0).color(FAINT));
            }
        });
        ui.add_space(4.0);
        let mut open: Option<String> = None;
        let mut select: Option<Sel> = None;
        card().inner_margin(Margin::symmetric(0, 4)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let Some(node) = node_at(&drive.tree, &self.explore_path) else {
                go_to = Some(0);
                return;
            };
            if node.children.is_empty() && node.big_files.is_empty() {
                let msg = match drive.status {
                    DriveStatus::Queued => "This drive is scanned right after the cache and leftover checks.",
                    DriveStatus::Scanning => "Folders appear here as soon as each one is fully measured.",
                    _ => "Nothing large in here — everything is in small files and folders.",
                };
                ui.horizontal(|ui| {
                    ui.add_space(16.0);
                    ui.label(RichText::new(msg).color(WEAK));
                });
                ui.add_space(6.0);
                return;
            }
            let max = node.children.first().map(|c| c.bytes).unwrap_or(0).max(node.big_files.first().map(|f| f.1).unwrap_or(0)).max(1);
            let shown_dirs: Vec<&DirNode> = node.children.iter().take(60).collect();
            // Folders and large files in one list, largest first.
            let mut rows: Vec<(bool, &str, u64, Option<&DirNode>)> = shown_dirs.iter().map(|c| (true, c.name.as_str(), c.bytes, Some(*c))).collect();
            rows.extend(node.big_files.iter().map(|(n, b)| (false, n.as_str(), *b, None)));
            rows.sort_by(|a, b| b.2.cmp(&a.2));
            let count = rows.len();
            for (n, (is_dir, name, bytes, child)) in rows.into_iter().enumerate() {
                let mut path = self.explore_path.clone();
                path.push(name.to_string());
                let s = if is_dir { Sel::Folder { drive: di, path } } else { Sel::File { drive: di, path, bytes } };
                let can_open = child.is_some_and(|c| !c.children.is_empty() || !c.big_files.is_empty());
                let (clicked, dbl) = tree_row(ui, is_dir, name, bytes, max, self.sel.as_ref() == Some(&s), can_open, n + 1 == count);
                if clicked {
                    select = Some(s);
                }
                if dbl {
                    open = Some(name.to_string());
                }
            }
            let shown: u64 = shown_dirs.iter().map(|c| c.bytes).sum::<u64>() + node.big_files.iter().map(|f| f.1).sum::<u64>();
            let rest = node.bytes.saturating_sub(shown);
            if rest > 0 {
                ui.horizontal(|ui| {
                    ui.add_space(52.0);
                    ui.label(RichText::new(format!("Smaller files and folders · {}", fmt_bytes(rest))).size(12.0).color(FAINT));
                });
                ui.add_space(4.0);
            }
        });
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            ui.label(RichText::new("Click a row to inspect it. Double-click or use › to open a folder.").size(11.5).color(FAINT));
        });
        if let Some(s) = select {
            self.sel = Some(s);
        }
        if let Some(i) = go_to {
            self.explore_path.truncate(i);
        }
        if let Some(n) = open {
            self.explore_path.push(n);
        }
    }

    // ---------------------------------------------------------- inspector --

    fn inspector(&mut self, ui: &mut Ui) {
        match self.sel.clone() {
            None => {
                ui.add_space(24.0);
                ui.label(RichText::new("Inspect anything").size(22.0).strong().color(TEXT));
                ui.add_space(6.0);
                ui.label(RichText::new("Click a finding or any folder to see what removing it would do — and how Mopper knows.").color(WEAK));
                ui.add_space(20.0);
                grouped(ui, "How Mopper sorts things", |ui| {
                    legend(ui, Group::CachesTemp, "Caches & temporary files", "Verified locations apps rebuild on their own. Selected for you.");
                    legend(ui, Group::Leftovers, "App leftovers", "Folders that match no installed app. Never selected for you.");
                });
            }
            Some(Sel::Finding(i)) => self.inspect_finding(ui, i),
            Some(Sel::Folder { drive, path }) => self.inspect_path(ui, drive, &path, None),
            Some(Sel::File { drive, path, bytes }) => self.inspect_path(ui, drive, &path, Some(bytes)),
        }
    }

    fn inspect_finding(&mut self, ui: &mut Ui, i: usize) {
        let f = self.findings[i].clone();
        let drive_total = self.drive_for(&f.paths[0]).map(|d| d.info.total).unwrap_or(0);
        header(ui, &f.title, &f.app, f.reclaimable(), drive_total);
        ui.add_space(10.0);
        match f.confidence {
            Confidence::Verified => pill(ui, "Safe to clean · rebuilt automatically", GREEN_TEXT, GREEN_BG),
            Confidence::Possible => pill(ui, "Possible leftover · not verified", AMBER_TEXT, AMBER_BG),
        };
        ui.add_space(18.0);
        grouped(ui, "If you remove this", |ui| {
            ui.label(RichText::new(&f.consequence).size(14.5).color(TEXT));
            ui.add_space(6.0);
            let how = match f.action {
                Action::DeleteNow => format!("Cleaning would free {} right away.", fmt_bytes(f.reclaimable())),
                Action::Recycle => format!("Cleaning would move {} to the Recycle Bin, so you can restore it.", fmt_bytes(f.reclaimable())),
            };
            ui.label(RichText::new(how).size(12.5).color(WEAK));
        });

        if !f.personal.is_empty() {
            let kept: u64 = f.personal.iter().map(|p| p.bytes).sum();
            let what = f.personal[0].label.to_lowercase();
            let head = if f.personal.len() == 1 { format!("{} of {what} will be kept", fmt_bytes(kept)) } else { format!("{} of personal data will be kept", fmt_bytes(kept)) };
            grouped(ui, "Personal data", |ui| {
                egui::CollapsingHeader::new(RichText::new(head).color(INDIGO).strong())
                    .id_salt(("personal", i))
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.label(RichText::new("This may be your only copy. Mopper leaves it in place unless you deliberately select it.").size(12.5).color(TEXT));
                        for p in &f.personal {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(format!("{} · {}", p.label, fmt_bytes(p.bytes))).size(12.5));
                                if ui.small_button("Show").clicked() {
                                    platform::show_in_explorer(&p.path);
                                }
                            });
                        }
                    });
            });
        }

        grouped(ui, "Why Mopper thinks this", |ui| {
            for e in &f.evidence {
                bullet(ui, e);
            }
            bullet(ui, &format!("{} files · newest changed {}.", fmt_count(f.files), fmt_age(f.newest)));
        });

        if !f.inside.is_empty() {
            grouped(ui, "Inside", |ui| mini_bars(ui, &f.inside, group_color(f.group)));
        }

        grouped(ui, if f.paths.len() == 1 { "Location" } else { "Locations" }, |ui| {
            for p in f.paths.iter().take(6) {
                path_row(ui, p);
            }
            if f.paths.len() > 6 {
                ui.label(RichText::new(format!("+ {} more", f.paths.len() - 6)).size(12.0).color(FAINT));
            }
        });
    }

    fn inspect_path(&mut self, ui: &mut Ui, di: usize, rel: &[String], file_bytes: Option<u64>) {
        let Some(drive) = self.drives.get(di) else { return };
        let mut path = drive.info.root.clone();
        for c in rel {
            path.push(c);
        }
        let node = if file_bytes.is_none() { node_at(&drive.tree, rel).cloned() } else { None };
        let bytes = file_bytes.or(node.as_ref().map(|n| n.bytes)).unwrap_or(0);
        let name = rel.last().cloned().unwrap_or_default();
        let parent = path.parent().map(|p| p.display().to_string()).unwrap_or_default();
        header(ui, &name, &parent, bytes, drive.info.total);
        ui.add_space(10.0);

        // A finding that is, or contains, this folder explains it best.
        let part_of = self.findings.iter().position(|f| f.paths.iter().any(|p| is_within(&path, p)));
        let contains: Vec<usize> = (0..self.findings.len())
            .filter(|&i| self.findings[i].paths.iter().any(|p| is_within(p, &path) && !is_within(&path, p)))
            .collect();
        let cx = knowledge::Context { dirs: &self.dirs, apps: &self.apps, apps_loaded: self.apps_loaded };
        let ex = knowledge::explain(&path, file_bytes.is_some(), &cx);
        let (badge, fg, bg, consequence, evidence) = match part_of {
            Some(fi) => {
                let f = &self.findings[fi];
                let (fg, bg) = if f.confidence == Confidence::Verified { (GREEN_TEXT, GREEN_BG) } else { (AMBER_TEXT, AMBER_BG) };
                (format!("Part of “{}”", f.title), fg, bg, f.consequence.clone(), f.evidence.clone())
            }
            None => {
                let (fg, bg) = verdict_colors(ex.verdict);
                (ex.badge.clone(), fg, bg, ex.consequence.clone(), ex.evidence.clone())
            }
        };
        pill(ui, &badge, fg, bg);
        ui.add_space(18.0);
        let mut jump = None;
        grouped(ui, "If you remove this", |ui| {
            ui.label(RichText::new(&consequence).size(14.5).color(TEXT));
            if let Some(fi) = part_of {
                ui.add_space(4.0);
                if ui.link("Open this finding").clicked() {
                    jump = Some(fi);
                }
            }
        });
        grouped(ui, "Why Mopper thinks this", |ui| {
            for e in &evidence {
                bullet(ui, e);
            }
            if let Some(n) = &node {
                bullet(ui, &format!("{} files · newest changed {}.", fmt_count(n.files), fmt_age(n.newest)));
                if n.cloud_bytes > 0 {
                    bullet(ui, &format!("Also holds {} of online-only files that take no space on this PC.", fmt_bytes(n.cloud_bytes)));
                }
                if n.denied {
                    bullet(ui, "Windows didn't let Mopper read part of this folder, so the real size may be larger.");
                }
            }
        });

        if !contains.is_empty() {
            let total: u64 = contains.iter().map(|&i| self.findings[i].reclaimable()).sum();
            grouped(ui, &format!("Mopper can clean {} inside", fmt_bytes(total)), |ui| {
                for &fi in contains.iter().take(8) {
                    let f = &self.findings[fi];
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(Vec2::new(10.0, 18.0), Sense::hover());
                        ui.painter().circle_filled(r.center(), 4.0, group_color(f.group));
                        if ui.link(format!("{} · {}", f.title, fmt_bytes(f.reclaimable()))).clicked() {
                            jump = Some(fi);
                        }
                    });
                }
            });
        }

        if let Some(n) = &node {
            let mut inside: Vec<(String, u64)> = n.children.iter().take(5).map(|c| (c.name.clone(), c.bytes)).collect();
            inside.extend(n.big_files.iter().take(2).cloned());
            inside.sort_by(|a, b| b.1.cmp(&a.1));
            inside.truncate(5);
            if !inside.is_empty() {
                grouped(ui, "Inside", |ui| mini_bars(ui, &inside, ACCENT));
            }
        }
        let mut open_here = false;
        grouped(ui, "Location", |ui| {
            path_row(ui, &path);
            if node.as_ref().is_some_and(|n| !n.children.is_empty()) {
                ui.add_space(4.0);
                if ui.link("Open in Mopper ›").clicked() {
                    open_here = true;
                }
            }
        });
        if open_here {
            self.explore_drive = di;
            self.explore_path = rel.to_vec();
        }
        if let Some(fi) = jump {
            self.sel = Some(Sel::Finding(fi));
        }
    }

    fn drive_for(&self, p: &std::path::Path) -> Option<&DriveState> {
        self.drives.iter().find(|d| is_within(p, &d.info.root))
    }
}

// ------------------------------------------------------------- helpers --

fn node_at<'a>(root: &'a DirNode, path: &[String]) -> Option<&'a DirNode> {
    let mut n = root;
    for c in path {
        n = n.child(c)?;
    }
    Some(n)
}

fn drive_letter(d: &Drive) -> String {
    let s = d.root.display().to_string();
    let t = s.trim_end_matches(['\\', '/']);
    if t.is_empty() { s } else { t.to_string() }
}

fn card() -> Frame {
    Frame::new().fill(CARD).corner_radius(12.0).inner_margin(Margin::symmetric(16, 12))
}

fn pill(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) -> egui::Response {
    Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| ui.label(RichText::new(text).size(12.5).color(fg).strong()))
        .response
}

/// iOS grouped-list header: small uppercase grey text above a card.
fn section(ui: &mut Ui, title: &str) {
    ui.horizontal(|ui| {
        ui.add_space(16.0);
        ui.label(RichText::new(title.to_uppercase()).size(11.5).color(WEAK));
    });
    ui.add_space(2.0);
}

/// A white inset card with an iOS-style header above it.
fn grouped<R>(ui: &mut Ui, title: &str, body: impl FnOnce(&mut Ui) -> R) -> R {
    section(ui, title);
    let r = card()
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui)
        })
        .inner;
    ui.add_space(18.0);
    r
}

/// Inset hairline separator, as between rows of an iOS list.
fn hairline(ui: &Ui, rect: Rect, inset: f32) {
    let y = rect.max.y - 0.5;
    ui.painter().line_segment([Pos2::new(rect.min.x + inset, y), Pos2::new(rect.max.x, y)], Stroke::new(1.0, BORDER));
}

/// iOS selection circle: filled blue with a check mark, or an empty ring.
fn check_circle(ui: &mut Ui, center: Pos2, on: &mut bool, id: egui::Id) -> egui::Response {
    let rect = Rect::from_center_size(center, Vec2::splat(24.0));
    let resp = ui.interact(rect, id, Sense::click());
    if resp.clicked() {
        *on = !*on;
    }
    let p = ui.painter();
    let t = ui.ctx().animate_bool(id, *on);
    if t > 0.0 {
        p.circle_filled(center, 11.0, ACCENT.gamma_multiply(t));
        let s = Stroke::new(2.0, Color32::WHITE.gamma_multiply(t));
        p.line_segment([center + Vec2::new(-4.5, 0.5), center + Vec2::new(-1.2, 3.8)], s);
        p.line_segment([center + Vec2::new(-1.2, 3.8), center + Vec2::new(5.0, -3.5)], s);
    }
    if t < 1.0 {
        p.circle_stroke(center, 10.5, Stroke::new(1.5, CHEVRON.gamma_multiply(1.0 - t)));
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn chevron(p: &egui::Painter, at: Pos2) {
    let s = Stroke::new(2.0, CHEVRON);
    p.line_segment([at + Vec2::new(-2.5, -5.0), at + Vec2::new(2.5, 0.0)], s);
    p.line_segment([at + Vec2::new(2.5, 0.0), at + Vec2::new(-2.5, 5.0)], s);
}

/// Settings-app style icon tile.
fn icon_tile(p: &egui::Painter, center: Pos2, color: Color32, glyph: Group) {
    let r = Rect::from_center_size(center, Vec2::splat(30.0));
    p.rect_filled(r, 7.0, color);
    let w = Stroke::new(2.0, Color32::WHITE);
    match glyph {
        Group::CachesTemp => {
            // Stacked layers.
            for (i, dy) in [-6.0f32, 0.0, 6.0].iter().enumerate() {
                let half = 8.0 - i as f32 * 1.5;
                p.line_segment([center + Vec2::new(-half, *dy), center + Vec2::new(half, *dy)], w);
            }
        }
        Group::Leftovers => {
            // An open box.
            let b = Rect::from_center_size(center + Vec2::new(0.0, 2.0), Vec2::new(16.0, 11.0));
            p.rect_stroke(b, 2.0, w, egui::StrokeKind::Middle);
            p.line_segment([b.left_top() + Vec2::new(-2.0, -4.0), b.left_top()], w);
            p.line_segment([b.right_top() + Vec2::new(2.0, -4.0), b.right_top()], w);
        }
    }
}

/// iOS segmented control. Returns the newly selected index, if changed.
fn segmented(ui: &mut Ui, items: &[String], selected: usize) -> Option<usize> {
    let seg_w = 64.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(seg_w * items.len() as f32 + 4.0, 28.0), Sense::hover());
    ui.painter().rect_filled(rect, 8.0, TRACK);
    let mut out = None;
    for (i, label) in items.iter().enumerate() {
        let r = Rect::from_min_size(Pos2::new(rect.min.x + 2.0 + seg_w * i as f32, rect.min.y + 2.0), Vec2::new(seg_w, 24.0));
        let resp = ui.interact(r, ui.scope_id().with(("seg", i)), Sense::click());
        if i == selected {
            ui.painter().rect_filled(r, 7.0, CARD);
        }
        let color = if i == selected { TEXT } else { WEAK };
        ui.painter().text(r.center(), Align2::CENTER_CENTER, label, FontId::proportional(13.0), color);
        if resp.clicked() && i != selected {
            out = Some(i);
        }
    }
    out
}

fn bullet(ui: &mut Ui, text: &str) {
    // Hanging indent: wrapped lines line up with the text, not the bullet.
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(RichText::new("•").color(FAINT));
        ui.add(egui::Label::new(RichText::new(text).size(13.0).color(TEXT)).wrap());
    });
    ui.add_space(2.0);
}

fn legend(ui: &mut Ui, g: Group, title: &str, text: &str) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(Vec2::new(30.0, 30.0), Sense::hover());
        icon_tile(ui.painter(), r.center(), group_color(g), g);
        ui.vertical(|ui| {
            ui.label(RichText::new(title).strong().color(TEXT));
            ui.label(RichText::new(text).size(12.5).color(WEAK));
        });
    });
    ui.add_space(6.0);
}

fn dot_label(ui: &mut Ui, color: Color32, text: &str) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(10.0, 14.0), Sense::hover());
    ui.painter().circle_filled(r.center(), 4.0, color);
    ui.label(RichText::new(text).size(12.0).color(WEAK));
}

/// Title, subtitle, size, and a small bar showing the share of the drive.
fn header(ui: &mut Ui, title: &str, sub: &str, bytes: u64, drive_total: u64) {
    ui.label(RichText::new(title).size(20.0).strong().color(TEXT));
    if !sub.is_empty() {
        ui.label(RichText::new(sub).size(12.5).color(WEAK));
    }
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(fmt_bytes(bytes)).size(26.0).strong().color(TEXT));
        if drive_total > 0 {
            let pct = bytes as f64 * 100.0 / drive_total as f64;
            let pct = if pct < 0.1 { "<0.1".to_string() } else { format!("{pct:.1}") };
            ui.label(RichText::new(format!("{pct}% of the drive")).size(12.5).color(WEAK));
        }
    });
    if drive_total > 0 {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width().min(360.0), 6.0), Sense::hover());
        ui.painter().rect_filled(rect, 3.0, TRACK);
        let w = (rect.width() * (bytes as f32 / drive_total as f32)).clamp(2.0, rect.width());
        ui.painter().rect_filled(Rect::from_min_size(rect.min, Vec2::new(w, 6.0)), 3.0, ACCENT);
    }
}

fn mini_bars(ui: &mut Ui, items: &[(String, u64)], color: Color32) {
    let max = items.iter().map(|i| i.1).max().unwrap_or(1).max(1);
    for (name, b) in items.iter().take(5) {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 22.0), Sense::hover());
        let p = ui.painter();
        let label_w = rect.width() - 150.0;
        let g = trunc(p, name, 12.5, TEXT, label_w.max(40.0));
        p.galley(Pos2::new(rect.min.x, rect.center().y - 8.0), g, TEXT);
        let bar = Rect::from_min_size(Pos2::new(rect.max.x - 140.0, rect.center().y - 3.0), Vec2::new(70.0, 6.0));
        p.rect_filled(bar, 3.0, TRACK);
        p.rect_filled(Rect::from_min_size(bar.min, Vec2::new((70.0 * *b as f32 / max as f32).max(2.0), 6.0)), 3.0, color);
        p.text(Pos2::new(rect.max.x, rect.center().y), Align2::RIGHT_CENTER, fmt_bytes(*b), FontId::proportional(12.5), WEAK);
    }
}

fn path_row(ui: &mut Ui, p: &std::path::Path) {
    ui.horizontal(|ui| {
        let w = ui.available_width() - 70.0;
        let g = trunc(ui.painter(), &p.display().to_string(), 12.0, WEAK, w.max(60.0));
        let (r, resp) = ui.allocate_exact_size(Vec2::new(w.max(60.0), 18.0), Sense::hover());
        ui.painter().galley(r.min, g, WEAK);
        resp.on_hover_text(p.display().to_string());
        if ui.small_button("Show").on_hover_text("Open in File Explorer").clicked() {
            platform::show_in_explorer(p);
        }
    });
}

/// One explorer row in iOS list style. Returns (clicked, opened).
#[allow(clippy::too_many_arguments)]
fn tree_row(ui: &mut Ui, folder: bool, name: &str, bytes: u64, max: u64, selected: bool, can_open: bool, last: bool) -> (bool, bool) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 38.0), Sense::click());
    let p = ui.painter().clone();
    if selected {
        p.rect_filled(rect.shrink2(Vec2::new(4.0, 1.0)), 8.0, ACCENT_BG);
    } else if resp.hovered() {
        p.rect_filled(rect.shrink2(Vec2::new(4.0, 1.0)), 8.0, HOVER);
    }
    // Small icon tile: blue folder or grey document.
    let c = Pos2::new(rect.min.x + 30.0, rect.center().y);
    if folder {
        let body = Rect::from_center_size(c + Vec2::new(0.0, 1.5), Vec2::new(20.0, 14.0));
        p.rect_filled(Rect::from_min_size(body.min + Vec2::new(0.0, -3.0), Vec2::new(9.0, 5.0)), 1.5, Color32::from_rgb(0x4A, 0xA3, 0xF5));
        p.rect_filled(body, 2.5, Color32::from_rgb(0x5A, 0xB0, 0xFF));
    } else {
        let doc = Rect::from_center_size(c, Vec2::new(14.0, 18.0));
        p.rect_filled(doc, 2.0, Color32::from_rgb(0xD1, 0xD1, 0xD6));
    }
    let size_w = 76.0;
    let bar_w = 110.0;
    let name_x = rect.min.x + 52.0;
    let name_w = (rect.max.x - size_w - bar_w - 52.0 - name_x).max(40.0);
    p.galley(Pos2::new(name_x, rect.center().y - 9.5), trunc(&p, name, 14.0, TEXT, name_w), TEXT);
    let bar = Rect::from_min_size(Pos2::new(rect.max.x - size_w - bar_w - 40.0, rect.center().y - 2.5), Vec2::new(bar_w, 5.0));
    p.rect_filled(bar, 2.5, TRACK);
    p.rect_filled(Rect::from_min_size(bar.min, Vec2::new((bar_w * bytes as f32 / max as f32).clamp(3.0, bar_w), 5.0)), 2.5, ACCENT);
    p.text(Pos2::new(rect.max.x - 36.0, rect.center().y), Align2::RIGHT_CENTER, fmt_bytes(bytes), FontId::proportional(13.5), WEAK);
    let mut opened = resp.double_clicked() && can_open;
    if can_open {
        let r = Rect::from_center_size(Pos2::new(rect.max.x - 20.0, rect.center().y), Vec2::new(26.0, 30.0));
        let b = ui.interact(r, ui.scope_id().with(("open", name)), Sense::click());
        if b.hovered() {
            p.rect_filled(r, 6.0, TRACK);
        }
        chevron(&p, r.center());
        if b.clicked() {
            opened = true;
        }
    }
    if !last {
        hairline(ui, rect, 52.0);
    }
    (resp.clicked() || opened, opened)
}

/// Single-line text, cut with "…" to fit `max_w`.
fn trunc(p: &egui::Painter, text: &str, size: f32, color: Color32, max_w: f32) -> Arc<egui::Galley> {
    let mut job = LayoutJob::single_section(text.to_string(), TextFormat { font_id: FontId::proportional(size), color, ..Default::default() });
    job.wrap.max_width = max_w;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job)
}

/// The Mopper mark: a drop on a rounded square.
fn logo(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 7.0, ACCENT);
    let c = r.center();
    p.circle_filled(c + Vec2::new(0.0, 2.5), 6.0, Color32::WHITE);
    p.add(egui::Shape::convex_polygon(
        vec![c + Vec2::new(0.0, -9.0), c + Vec2::new(5.2, 0.0), c + Vec2::new(-5.2, 0.0)],
        Color32::WHITE,
        Stroke::NONE,
    ));
}

fn setup_style(ctx: &egui::Context) {
    ctx.set_theme(egui::ThemePreference::Light);
    // Use Windows' own UI font when available: native look, zero extra bytes.
    let mut fonts = FontDefinitions::default();
    let candidates: Vec<PathBuf> = std::env::var_os("SystemRoot")
        .map(|w| vec![PathBuf::from(&w).join("Fonts").join("segoeui.ttf")])
        .unwrap_or_default();
    for path in candidates {
        if let Ok(bytes) = std::fs::read(&path) {
            fonts.font_data.insert("segoe".into(), Arc::new(FontData::from_owned(bytes)));
            fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "segoe".into());
        }
    }
    ctx.set_fonts(fonts);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 5.0);
        s.spacing.button_padding = Vec2::new(10.0, 4.0);
        s.visuals.panel_fill = BG;
        s.visuals.window_fill = CARD;
        s.visuals.override_text_color = None;
        s.visuals.hyperlink_color = ACCENT;
        s.visuals.selection.bg_fill = ACCENT;
        s.visuals.widgets.noninteractive.fg_stroke.color = TEXT;
        s.visuals.widgets.inactive.corner_radius = CornerRadius::same(6);
        s.visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
        s.visuals.widgets.active.corner_radius = CornerRadius::same(6);
        for t in s.text_styles.values_mut() {
            t.size = (t.size * 1.05).round();
        }
    });
}
