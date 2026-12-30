//! Pure, read-only space recovery planner operating strictly on in-memory scan
//! data with zero disk I/O, zero writes, and zero program launches.
//!
//! Given a user's target free-space amount (e.g. `"20 GB"`), ranks candidates
//! on the selected drive into three explicit safety tiers:
//!
//! 1. **Safe cleanable** (`PlanTier::Safe`): verified, preselectable, cleanable
//!    findings (`Action::DeleteNow` ahead of `Action::Recycle`, largest
//!    reclaimable first, excluding kept personal data). Only these indices are
//!    ever returned in `SpacePlan::safe_finding_indices`.
//! 2. **Verified opt-in and held** (`PlanTier::VerifiedOptInOrHeld`): read-only
//!    guidance for verified findings with `preselect == false` and held /
//!    cleanup-off rules (including `DECISION_28` developer caches and
//!    administrator-only rules).
//! 3. **Uncertain or manual** (`PlanTier::UncertainOrManual`): read-only
//!    guidance for `Confidence::Possible` findings (excluding kept personal
//!    data), measured Windows-managed storage (`Recycle Bin`, `Windows.old`,
//!    `hiberfil.sys`), removable installed apps with measured install-folder
//!    sizes, and large folders from `DriveState::tree` with overlap deduction
//!    so the same bytes are never counted twice.

use crate::model::{amount, Action, Confidence, DirNode, Finding};
use crate::platform::{is_within, is_within_norm, norm, WinTool};
use std::path::{Path, PathBuf};

/// Plain-English hint returned when a target size string cannot be parsed.
pub const INVALID_TARGET_HINT: &str = "Enter a size like 20 GB or 500 MB";

/// Quick target presets offered inside the *Free up space* card.
pub const TARGET_PRESETS: [&str; 3] = ["5 GB", "10 GB", "20 GB"];

/// Maximum removable apps shown in Tier 3 guidance so the card stays scannable.
const MAX_PLAN_APPS: usize = 6;

/// Maximum large folders shown in Tier 3 guidance so the card stays scannable.
const MAX_PLAN_FOLDERS: usize = 6;

/// Safety tier for a row in a [`SpacePlan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PlanTier {
    /// Verified, preselectable, cleanable finding (eligible for *Tick safe items*).
    Safe,
    /// Verified opt-in (`preselect == false`) or held/cleanup-off finding (read-only guidance).
    VerifiedOptInOrHeld,
    /// `Confidence::Possible` finding, Windows-managed storage, removable app, or large folder.
    UncertainOrManual,
}

/// In-place UI action attached to a [`PlanItem`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanAction {
    /// Open and scroll to a finding row in the checklist.
    OpenFinding(usize),
    /// Open the matching Windows tool (decision 18).
    OpenManagedTool(WinTool),
    /// Show Windows-managed command directions in place (e.g. `powercfg /h off`).
    ShowManagedDirections(&'static str),
    /// Expand *Installed apps* in place and filter to this app.
    OpenInstalledApp(String),
    /// Open this folder in *Inspected folder* in place.
    InspectFolder(PathBuf),
}

/// One row in the ranked recovery plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanItem {
    pub tier: PlanTier,
    pub title: String,
    /// Plain-English consequence (with hold reason when applicable).
    pub consequence: String,
    /// Short disposition or safety label (e.g. `"Delete now"`, `"To Recycle Bin"`, `"Held"`).
    pub badge: &'static str,
    /// Reclaimable or measured bytes represented by this row (excluding kept personal data
    /// and already-counted overlaps).
    pub bytes: u64,
    /// Non-zero means `bytes` is a lower bound (`≥`).
    pub unreadable: u32,
    pub action: PlanAction,
}

/// Deterministic, read-only space recovery plan for the selected drive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpacePlan {
    pub target_bytes: u64,
    /// Bytes from Tier 1 items with `Action::DeleteNow` (freed immediately on confirm).
    pub safe_now_bytes: u64,
    /// Bytes from Tier 1 items with `Action::Recycle` (freed only after emptying Recycle Bin).
    pub safe_recycle_bytes: u64,
    /// Total bytes covered by Tier 1 safe items (`safe_now_bytes + safe_recycle_bytes`).
    pub covered_bytes: u64,
    /// Remaining bytes still needed beyond Tier 1 safe items (`target_bytes - covered_bytes`).
    pub shortfall_bytes: u64,
    /// Finding indices in Tier 1 that *Tick safe items* may select.
    pub safe_finding_indices: Vec<usize>,
    /// All plan rows ordered safest-first across Tiers 1, 2, and 3.
    pub items: Vec<PlanItem>,
}

/// Borrowed view of one finding on the selected drive.
pub struct FindingInput<'a> {
    pub index: usize,
    pub finding: &'a Finding,
    /// True when the row can currently be selected (`MopperApp::is_row_selectable`).
    pub selectable: bool,
    /// True when the finding was already cleaned in this session.
    pub already_cleaned: bool,
}

/// Measured Windows-managed storage entry on the selected drive.
#[derive(Clone, Debug)]
pub struct ManagedInput {
    pub name: &'static str,
    pub consequence: &'static str,
    pub bytes: u64,
    /// Optional path covered by this managed entry (e.g. `<drive>\Windows.old`)
    /// so large-folder guidance never counts it twice.
    pub path: Option<PathBuf>,
    pub action: PlanAction,
}

/// Removable installed app on the selected drive with a measured install folder.
#[derive(Clone, Debug)]
pub struct AppInput {
    pub name: String,
    pub install_folder: PathBuf,
    pub bytes: u64,
    pub unreadable: bool,
}

/// All in-memory inputs for planning space recovery on one drive.
pub struct PlanInput<'a> {
    pub target_bytes: u64,
    pub drive_root: &'a Path,
    pub findings: &'a [FindingInput<'a>],
    pub managed: &'a [ManagedInput],
    pub apps: &'a [AppInput],
    pub tree: &'a DirNode,
}

/// Parses a plain-English size string such as `"20 GB"`, `"500 MB"`, `"1.5 GiB"`,
/// or `"1024 B"` into bytes using binary (1024-based) units matching Windows and
/// `model::fmt_bytes`.
///
/// Rejects empty strings, zero, negative numbers, NaN/infinity, missing or unknown
/// units, overflow, and malformed input with [`INVALID_TARGET_HINT`].
pub fn parse_target_bytes(input: &str) -> Result<u64, &'static str> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(INVALID_TARGET_HINT);
    }

    // Split leading numeric portion (digits and at most one decimal point) from unit.
    let bytes = trimmed.as_bytes();
    let mut num_end = 0usize;
    let mut saw_digit = false;
    let mut saw_dot = false;
    while num_end < bytes.len() {
        let b = bytes[num_end];
        if b.is_ascii_digit() {
            saw_digit = true;
            num_end += 1;
        } else if b == b'.' && !saw_dot {
            saw_dot = true;
            num_end += 1;
        } else {
            break;
        }
    }

    if !saw_digit {
        return Err(INVALID_TARGET_HINT);
    }

    let num_str = &trimmed[..num_end];
    let unit_str = trimmed[num_end..].trim();
    if unit_str.is_empty() {
        return Err(INVALID_TARGET_HINT);
    }

    let multiplier: u128 = match unit_str.to_ascii_lowercase().as_str() {
        "b" => 1,
        "kb" | "kib" => 1u128 << 10,
        "mb" | "mib" => 1u128 << 20,
        "gb" | "gib" => 1u128 << 30,
        "tb" | "tib" => 1u128 << 40,
        _ => return Err(INVALID_TARGET_HINT),
    };

    let (int_part, frac_part) = match num_str.split_once('.') {
        Some((i, f)) => (i, f),
        None => (num_str, ""),
    };

    // Parse integer part in u128 with overflow check.
    let mut whole: u128 = 0;
    for b in int_part.bytes() {
        let d = (b - b'0') as u128;
        whole = whole
            .checked_mul(10)
            .and_then(|v| v.checked_add(d))
            .ok_or(INVALID_TARGET_HINT)?;
    }

    let whole_bytes = whole.checked_mul(multiplier).ok_or(INVALID_TARGET_HINT)?;

    // Parse up to 9 fractional digits accurately in u128 (rounding to nearest byte).
    let frac_trimmed = frac_part.trim_end_matches('0');
    let frac_bytes: u128 = if frac_trimmed.is_empty() {
        0
    } else {
        let take = frac_trimmed.len().min(9);
        let mut frac_val: u128 = 0;
        let mut scale: u128 = 1;
        for b in frac_trimmed.as_bytes()[..take].iter() {
            let d = (b - b'0') as u128;
            frac_val = frac_val * 10 + d;
            scale *= 10;
        }
        let numer = frac_val
            .checked_mul(multiplier)
            .ok_or(INVALID_TARGET_HINT)?;
        (numer + scale / 2) / scale
    };

    let total = whole_bytes
        .checked_add(frac_bytes)
        .ok_or(INVALID_TARGET_HINT)?;

    if total == 0 || total > u64::MAX as u128 {
        return Err(INVALID_TARGET_HINT);
    }

    Ok(total as u64)
}

/// Builds a deterministic, safest-first recovery plan from in-memory drive data.
pub fn build_plan(input: &PlanInput<'_>) -> SpacePlan {
    let mut tier1_candidates: Vec<&FindingInput<'_>> = Vec::new();
    let mut tier2_opt_in: Vec<&FindingInput<'_>> = Vec::new();
    let mut tier2_held: Vec<&FindingInput<'_>> = Vec::new();
    let mut tier3_possible: Vec<&FindingInput<'_>> = Vec::new();

    for fi in input.findings {
        if fi.already_cleaned {
            continue;
        }
        let f = fi.finding;
        let reclaimable = f.reclaimable();
        if reclaimable == 0 {
            continue;
        }

        let is_safe = f.confidence == Confidence::Verified
            && f.preselect
            && f.cleanable()
            && fi.selectable
            && f.hold().is_none();

        if is_safe {
            tier1_candidates.push(fi);
        } else if f.hold().is_some() {
            tier2_held.push(fi);
        } else if f.confidence == Confidence::Verified {
            if f.cleanable() && fi.selectable {
                tier2_opt_in.push(fi);
            } else {
                tier2_held.push(fi);
            }
        } else {
            // Confidence::Possible without a hold -> Tier 3 read-only guidance.
            tier3_possible.push(fi);
        }
    }

    // Sort Tier 1: DeleteNow before Recycle, largest reclaimable first, then index.
    tier1_candidates.sort_by(|a, b| {
        action_rank(a.finding.action)
            .cmp(&action_rank(b.finding.action))
            .then_with(|| b.finding.reclaimable().cmp(&a.finding.reclaimable()))
            .then_with(|| a.index.cmp(&b.index))
    });

    let mut items: Vec<PlanItem> = Vec::new();
    let mut safe_finding_indices: Vec<usize> = Vec::new();
    let mut safe_now_bytes: u64 = 0;
    let mut safe_recycle_bytes: u64 = 0;
    let mut covered_paths: Vec<(Vec<PathBuf>, u64)> = Vec::new();

    for fi in tier1_candidates {
        let covered_so_far = safe_now_bytes.saturating_add(safe_recycle_bytes);
        if covered_so_far >= input.target_bytes {
            break;
        }
        let f = fi.finding;
        let bytes = f.reclaimable();
        match f.action {
            Action::DeleteNow => safe_now_bytes = safe_now_bytes.saturating_add(bytes),
            Action::Recycle => safe_recycle_bytes = safe_recycle_bytes.saturating_add(bytes),
        }
        safe_finding_indices.push(fi.index);
        if !f.paths.is_empty() {
            covered_paths.push((f.paths.clone(), bytes));
        }
        items.push(PlanItem {
            tier: PlanTier::Safe,
            title: f.title.clone(),
            consequence: f.consequence.clone(),
            badge: match f.action {
                Action::DeleteNow => "Delete now",
                Action::Recycle => "To Recycle Bin",
            },
            bytes,
            unreadable: f.unreadable,
            action: PlanAction::OpenFinding(fi.index),
        });
    }

    let covered_bytes = safe_now_bytes.saturating_add(safe_recycle_bytes);
    let shortfall_bytes = input.target_bytes.saturating_sub(covered_bytes);

    if shortfall_bytes > 0 {
        // Tier 2a: Verified opt-in cleanable findings (e.g. crash dumps, error reports).
        tier2_opt_in.sort_by(|a, b| {
            action_rank(a.finding.action)
                .cmp(&action_rank(b.finding.action))
                .then_with(|| b.finding.reclaimable().cmp(&a.finding.reclaimable()))
                .then_with(|| a.index.cmp(&b.index))
        });
        for fi in tier2_opt_in {
            let f = fi.finding;
            let bytes = f.reclaimable();
            if !f.paths.is_empty() {
                covered_paths.push((f.paths.clone(), bytes));
            }
            items.push(PlanItem {
                tier: PlanTier::VerifiedOptInOrHeld,
                title: f.title.clone(),
                consequence: f.consequence.clone(),
                badge: match f.action {
                    Action::DeleteNow => "Opt-in · delete",
                    Action::Recycle => "Opt-in · Bin",
                },
                bytes,
                unreadable: f.unreadable,
                action: PlanAction::OpenFinding(fi.index),
            });
        }

        // Tier 2b: Held or cleanup-off findings (including DECISION_28 dev caches & admin-only).
        tier2_held.sort_by(|a, b| {
            b.finding
                .reclaimable()
                .cmp(&a.finding.reclaimable())
                .then_with(|| a.index.cmp(&b.index))
        });
        for fi in tier2_held {
            let f = fi.finding;
            let bytes = f.reclaimable();
            if !f.paths.is_empty() {
                covered_paths.push((f.paths.clone(), bytes));
            }
            let consequence = match f.hold() {
                Some(reason) if !f.consequence.is_empty() => {
                    format!("{} {reason}", f.consequence)
                }
                Some(reason) => reason.to_string(),
                None => f.consequence.clone(),
            };
            items.push(PlanItem {
                tier: PlanTier::VerifiedOptInOrHeld,
                title: f.title.clone(),
                consequence,
                badge: "Held",
                bytes,
                unreadable: f.unreadable,
                action: PlanAction::OpenFinding(fi.index),
            });
        }

        // Tier 3a: Confidence::Possible findings (excluding kept personal data).
        tier3_possible.sort_by(|a, b| {
            b.finding
                .reclaimable()
                .cmp(&a.finding.reclaimable())
                .then_with(|| a.index.cmp(&b.index))
        });
        for fi in tier3_possible {
            let f = fi.finding;
            let bytes = f.reclaimable();
            if !f.paths.is_empty() {
                covered_paths.push((f.paths.clone(), bytes));
            }
            items.push(PlanItem {
                tier: PlanTier::UncertainOrManual,
                title: f.title.clone(),
                consequence: f.consequence.clone(),
                badge: "Possible",
                bytes,
                unreadable: f.unreadable,
                action: PlanAction::OpenFinding(fi.index),
            });
        }

        // Tier 3b: Windows-managed storage entries with measured bytes.
        let mut managed_sorted: Vec<&ManagedInput> =
            input.managed.iter().filter(|m| m.bytes > 0).collect();
        managed_sorted.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(b.name)));
        for m in managed_sorted {
            if let Some(p) = &m.path {
                covered_paths.push((vec![p.clone()], m.bytes));
            }
            items.push(PlanItem {
                tier: PlanTier::UncertainOrManual,
                title: m.name.to_string(),
                consequence: m.consequence.to_string(),
                badge: "Windows",
                bytes: m.bytes,
                unreadable: 0,
                action: m.action.clone(),
            });
        }

        // Tier 3c: Removable installed apps with measured install-folder sizes.
        let mut apps_sorted: Vec<&AppInput> = input.apps.iter().filter(|a| a.bytes > 0).collect();
        apps_sorted.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
        for app in apps_sorted.into_iter().take(MAX_PLAN_APPS) {
            covered_paths.push((vec![app.install_folder.clone()], app.bytes));
            items.push(PlanItem {
                tier: PlanTier::UncertainOrManual,
                title: app.name.clone(),
                consequence:
                    "Uninstalling removes this app using its own uninstaller in Installed apps."
                        .to_string(),
                badge: "Installed app",
                bytes: app.bytes,
                unreadable: u32::from(app.unreadable),
                action: PlanAction::OpenInstalledApp(app.name.clone()),
            });
        }

        // Tier 3d: Large top-level or user folders not already covered by planned items.
        let mut folder_candidates = collect_folder_candidates(input.drive_root, input.tree);
        let mut plan_folders: Vec<PlanItem> = Vec::new();
        for cand in folder_candidates.drain(..) {
            let Some(net_bytes) = deduct_covered_bytes(
                input.drive_root,
                input.tree,
                &cand.full_path,
                cand.bytes,
                &covered_paths,
            ) else {
                continue;
            };
            if net_bytes == 0 {
                continue;
            }
            plan_folders.push(PlanItem {
                tier: PlanTier::UncertainOrManual,
                title: cand.display_name,
                consequence:
                    "Large folder on this drive. Inspect before moving or deleting anything."
                        .to_string(),
                badge: "Large folder",
                bytes: net_bytes,
                unreadable: cand.unreadable,
                action: PlanAction::InspectFolder(cand.full_path),
            });
        }
        plan_folders.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.title.cmp(&b.title)));
        items.extend(plan_folders.into_iter().take(MAX_PLAN_FOLDERS));
    }

    SpacePlan {
        target_bytes: input.target_bytes,
        safe_now_bytes,
        safe_recycle_bytes,
        covered_bytes,
        shortfall_bytes,
        safe_finding_indices,
        items,
    }
}

/// Formats a plain-English, consequence-first summary line for a [`SpacePlan`].
pub fn format_summary(plan: &SpacePlan) -> String {
    let target = amount(plan.target_bytes);
    if plan.covered_bytes == 0 {
        return format!(
            "No safe caches to tick right now ({target} short of {target}). Review the read-only options below."
        );
    }

    let safe_part = match (plan.safe_now_bytes > 0, plan.safe_recycle_bytes > 0) {
        (true, false) => format!("Safe caches can free {} now", amount(plan.safe_now_bytes)),
        (false, true) => format!(
            "Safe items can move {} to the Recycle Bin (empty the Bin to free it)",
            amount(plan.safe_recycle_bytes)
        ),
        (true, true) => format!(
            "Safe items can free {} now and move {} to the Recycle Bin (empty the Bin to free it)",
            amount(plan.safe_now_bytes),
            amount(plan.safe_recycle_bytes)
        ),
        (false, false) => unreachable!(),
    };

    if plan.shortfall_bytes == 0 {
        format!("{safe_part} — reaches your {target} target.")
    } else {
        format!(
            "{safe_part} ({} short of {target}).",
            amount(plan.shortfall_bytes)
        )
    }
}

fn action_rank(action: Action) -> u8 {
    match action {
        Action::DeleteNow => 0,
        Action::Recycle => 1,
    }
}

struct FolderCandidate {
    full_path: PathBuf,
    display_name: String,
    bytes: u64,
    unreadable: u32,
}

/// Collects large top-level folders and user profile subfolders from `tree`,
/// skipping `Windows`, `Windows.old`, and `$Recycle.Bin` (handled elsewhere)
/// and expanding `Users\<profile>\*` (excluding `AppData`) so users see
/// actionable folders like `Users\Alice\Videos` instead of one opaque `Users`
/// total.
fn collect_folder_candidates(drive_root: &Path, tree: &DirNode) -> Vec<FolderCandidate> {
    let mut out = Vec::new();
    let sep = std::path::MAIN_SEPARATOR_STR;

    for child in &tree.children {
        if child.bytes == 0 {
            continue;
        }
        if child.name.eq_ignore_ascii_case("Windows")
            || child.name.eq_ignore_ascii_case("Windows.old")
            || child.name.eq_ignore_ascii_case("$Recycle.Bin")
        {
            continue;
        }
        if child.name.eq_ignore_ascii_case("Users") && !child.children.is_empty() {
            for profile in &child.children {
                if profile.bytes == 0 {
                    continue;
                }
                if profile.children.is_empty() {
                    let full_path = drive_root.join(&child.name).join(&profile.name);
                    out.push(FolderCandidate {
                        full_path,
                        display_name: format!("{}{sep}{}", child.name, profile.name),
                        bytes: profile.bytes,
                        unreadable: profile.unreadable,
                    });
                } else {
                    for sub in &profile.children {
                        if sub.bytes == 0 || sub.name.eq_ignore_ascii_case("AppData") {
                            continue;
                        }
                        let full_path = drive_root
                            .join(&child.name)
                            .join(&profile.name)
                            .join(&sub.name);
                        out.push(FolderCandidate {
                            full_path,
                            display_name: format!(
                                "{}{sep}{}{sep}{}",
                                child.name, profile.name, sub.name
                            ),
                            bytes: sub.bytes,
                            unreadable: sub.unreadable,
                        });
                    }
                }
            }
            continue;
        }

        out.push(FolderCandidate {
            full_path: drive_root.join(&child.name),
            display_name: child.name.clone(),
            bytes: child.bytes,
            unreadable: child.unreadable,
        });
    }

    out
}

/// Looks up the measured byte size of `path` inside the scanned `tree` rooted
/// at `drive_root`, matching path components case-insensitively. Returns `None`
/// if `path` is outside `drive_root` or absent from `tree`.
fn tree_node_bytes(drive_root: &Path, tree: &DirNode, path: &Path) -> Option<u64> {
    if !is_within(path, drive_root) {
        return None;
    }
    let root_str = drive_root.to_string_lossy();
    let path_str = path.to_string_lossy();
    let root_count = root_str
        .split(['\\', '/'])
        .filter(|seg| !seg.is_empty())
        .count();
    let mut segs = path_str.split(['\\', '/']).filter(|seg| !seg.is_empty());
    for _ in 0..root_count {
        segs.next()?;
    }
    let mut node = tree;
    for seg in segs {
        node = node.child(seg)?;
    }
    Some(node.bytes)
}

/// Deduplicates equal paths and drops any path strictly inside another path in
/// the same entry.
fn collapse_nested_paths(paths: &[PathBuf]) -> Vec<(&Path, String)> {
    let mut unique: Vec<(&Path, String)> = Vec::with_capacity(paths.len());
    for p in paths {
        let n = norm(p);
        if !unique.iter().any(|(_, existing)| *existing == n) {
            unique.push((p.as_path(), n));
        }
    }
    let all_norms: Vec<String> = unique.iter().map(|(_, n)| n.clone()).collect();
    unique
        .into_iter()
        .filter(|(_, n)| {
            !all_norms
                .iter()
                .any(|other| other != n && is_within_norm(n, other))
        })
        .collect()
}

/// Merges equal normalized paths by maximum bytes and drops paths strictly
/// inside another path in `entries`.
fn dedup_path_deductions(entries: &mut Vec<(String, u64)>) {
    let mut merged: Vec<(String, u64)> = Vec::with_capacity(entries.len());
    for (path, bytes) in entries.drain(..) {
        if let Some((_, existing)) = merged.iter_mut().find(|(p, _)| *p == path) {
            *existing = (*existing).max(bytes);
        } else {
            merged.push((path, bytes));
        }
    }
    let paths_snapshot: Vec<String> = merged.iter().map(|(p, _)| p.clone()).collect();
    merged.retain(|(p, _)| {
        !paths_snapshot
            .iter()
            .any(|other| other != p && is_within_norm(p, other))
    });
    *entries = merged;
}

/// Deducts bytes of any already-planned items inside `folder_path` so the same
/// bytes are never counted twice. Returns `None` if `folder_path` is itself
/// equal to or inside an already-planned path.
fn deduct_covered_bytes(
    drive_root: &Path,
    tree: &DirNode,
    folder_path: &Path,
    folder_bytes: u64,
    covered: &[(Vec<PathBuf>, u64)],
) -> Option<u64> {
    let folder_norm = norm(folder_path);
    let mut path_deductions: Vec<(String, u64)> = Vec::new();
    let mut multi_entries: Vec<(Vec<(&Path, String)>, u64)> = Vec::new();

    for (paths, bytes) in covered {
        if paths.iter().any(|p| is_within_norm(&folder_norm, &norm(p))) {
            return None;
        }
        if *bytes == 0 || paths.is_empty() {
            continue;
        }

        let collapsed = collapse_nested_paths(paths);
        let total_collapsed = collapsed.len();
        let inside: Vec<(&Path, String)> = collapsed
            .into_iter()
            .filter(|(_, n)| is_within_norm(n, &folder_norm))
            .collect();
        if inside.is_empty() {
            continue;
        }

        if inside.len() == total_collapsed {
            if inside.len() == 1 {
                path_deductions.push((inside[0].1.clone(), *bytes));
            } else {
                multi_entries.push((inside, *bytes));
            }
        } else {
            let mut remaining_cap = *bytes;
            for (p, norm_p) in inside {
                if remaining_cap == 0 {
                    break;
                }
                if let Some(node_bytes) = tree_node_bytes(drive_root, tree, p) {
                    let take = node_bytes.min(remaining_cap);
                    if take > 0 {
                        remaining_cap = remaining_cap.saturating_sub(take);
                        path_deductions.push((norm_p, take));
                    }
                }
            }
        }
    }

    dedup_path_deductions(&mut path_deductions);

    let mut accepted_multi: Vec<(Vec<String>, u64)> = Vec::new();
    if !multi_entries.is_empty() {
        multi_entries.sort_by_key(|a| std::cmp::Reverse(a.1));
        for (m_paths, m_bytes) in multi_entries {
            let uncovered: Vec<(&Path, String)> = m_paths
                .iter()
                .filter(|(_, n)| {
                    !path_deductions.iter().any(|(d, _)| is_within_norm(n, d))
                        && !accepted_multi
                            .iter()
                            .any(|(mp, _)| mp.iter().any(|d| is_within_norm(n, d)))
                })
                .cloned()
                .collect();

            if uncovered.is_empty() {
                continue;
            }
            if uncovered.len() == m_paths.len() {
                let m_norms: Vec<String> = m_paths.into_iter().map(|(_, n)| n).collect();
                path_deductions.retain(|(d, _)| !m_norms.iter().any(|m| is_within_norm(d, m)));
                accepted_multi.push((m_norms, m_bytes));
            } else {
                let mut remaining_cap = m_bytes;
                let mut added = false;
                for (p, norm_p) in uncovered {
                    if remaining_cap == 0 {
                        break;
                    }
                    if let Some(node_bytes) = tree_node_bytes(drive_root, tree, p) {
                        let take = node_bytes.min(remaining_cap);
                        if take > 0 {
                            remaining_cap = remaining_cap.saturating_sub(take);
                            path_deductions.push((norm_p, take));
                            added = true;
                        }
                    }
                }
                if added {
                    dedup_path_deductions(&mut path_deductions);
                }
            }
        }
    }

    let mut total_deducted: u64 = 0;
    for (_, b) in path_deductions {
        total_deducted = total_deducted.saturating_add(b);
    }
    for (_, b) in accepted_multi {
        total_deducted = total_deducted.saturating_add(b);
    }

    Some(folder_bytes.saturating_sub(total_deducted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Group, PersonalData, Scope};

    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;

    fn make_finding(
        title: &str,
        path: &str,
        bytes: u64,
        confidence: Confidence,
        action: Action,
        preselect: bool,
        rule: Option<&'static str>,
    ) -> Finding {
        Finding {
            group: if confidence == Confidence::Verified {
                Group::CachesTemp
            } else {
                Group::Leftovers
            },
            title: title.to_string(),
            app: title.to_string(),
            paths: vec![PathBuf::from(path)],
            bytes,
            files: 10,
            newest: 0,
            confidence,
            action,
            consequence: format!("Removing {title} frees space."),
            evidence: vec![],
            personal: vec![],
            inside: vec![],
            preselect,
            rebuilt: action == Action::DeleteNow,
            rule,
            scope: Scope::default(),
            seen: vec![],
            measured_at: 0,
            unreadable: 0,
            exclude: vec![],
            denied: vec![],
            left_by: None,
        }
    }

    #[test]
    fn parse_target_bytes_accepts_valid_units_decimals_and_spacing() {
        assert_eq!(parse_target_bytes("1 B"), Ok(1));
        assert_eq!(parse_target_bytes("512b"), Ok(512));
        assert_eq!(parse_target_bytes("1 KB"), Ok(1024));
        assert_eq!(parse_target_bytes("2 KiB"), Ok(2048));
        assert_eq!(parse_target_bytes("500 MB"), Ok(500 * MIB));
        assert_eq!(parse_target_bytes("500mib"), Ok(500 * MIB));
        assert_eq!(parse_target_bytes("20 GB"), Ok(20 * GIB));
        assert_eq!(parse_target_bytes("  20gb  "), Ok(20 * GIB));
        assert_eq!(parse_target_bytes("1.5 GB"), Ok(GIB + 512 * MIB));
        assert_eq!(parse_target_bytes("0.5 GiB"), Ok(512 * MIB));
        assert_eq!(parse_target_bytes(".5 GB"), Ok(512 * MIB));
        assert_eq!(parse_target_bytes("1 TB"), Ok(1024 * GIB));
        assert_eq!(parse_target_bytes("1.5 TiB"), Ok(1536 * GIB));
    }

    #[test]
    fn parse_target_bytes_rejects_zero_negative_nan_overflow_and_malformed() {
        for bad in [
            "",
            "   ",
            "0",
            "0 B",
            "0 GB",
            "0.0 MB",
            "-5 GB",
            "abc",
            "NaN GB",
            "inf GB",
            "20",
            "20 XB",
            "1.2.3 GB",
            "999999999999 TB",
            "GB",
        ] {
            assert_eq!(
                parse_target_bytes(bad),
                Err(INVALID_TARGET_HINT),
                "expected error for {bad:?}"
            );
        }
    }

    #[test]
    fn tier1_orders_delete_now_before_recycle_and_stops_when_target_met() {
        let f_rec_big = make_finding(
            "User temp files",
            "/c/Temp",
            3 * GIB,
            Confidence::Verified,
            Action::Recycle,
            true,
            Some("user-temp"),
        );
        let f_del_small = make_finding(
            "Explorer thumbnails",
            "/c/Explorer",
            GIB,
            Confidence::Verified,
            Action::DeleteNow,
            true,
            Some("thumbnails"),
        );
        let f_del_big = make_finding(
            "DirectX shader cache",
            "/c/DXCache",
            1536 * MIB,
            Confidence::Verified,
            Action::DeleteNow,
            true,
            Some("d3d-shaders"),
        );
        let findings = [
            FindingInput {
                index: 0,
                finding: &f_rec_big,
                selectable: true,
                already_cleaned: false,
            },
            FindingInput {
                index: 1,
                finding: &f_del_small,
                selectable: true,
                already_cleaned: false,
            },
            FindingInput {
                index: 2,
                finding: &f_del_big,
                selectable: true,
                already_cleaned: false,
            },
        ];

        let plan = build_plan(&PlanInput {
            target_bytes: 2 * GIB,
            drive_root: Path::new("/c"),
            findings: &findings,
            managed: &[],
            apps: &[],
            tree: &DirNode::default(),
        });

        // Picks DirectX (1.5 GB DeleteNow) then Thumbnails (1 GB DeleteNow) -> 2.5 GB >= 2 GB.
        // Never includes Recycle item because DeleteNow alone met the target.
        assert_eq!(plan.safe_finding_indices, vec![2, 1]);
        assert_eq!(plan.safe_now_bytes, 2560 * MIB);
        assert_eq!(plan.safe_recycle_bytes, 0);
        assert_eq!(plan.covered_bytes, 2560 * MIB);
        assert_eq!(plan.shortfall_bytes, 0);
        assert!(plan.items.iter().all(|it| it.tier == PlanTier::Safe));
        assert!(format_summary(&plan).contains("reaches your"));
    }

    #[test]
    fn possible_findings_opt_in_and_held_rules_never_enter_safe_ticks() {
        let f_safe = make_finding(
            "Thumbnails",
            "/c/Explorer",
            GIB,
            Confidence::Verified,
            Action::DeleteNow,
            true,
            Some("thumbnails"),
        );
        let f_opt_in = make_finding(
            "Crash dumps",
            "/c/CrashDumps",
            2 * GIB,
            Confidence::Verified,
            Action::Recycle,
            false,
            Some("crash-dumps"),
        );
        // DECISION_28 developer cache rule (npm-cache is held while DECISION_28 == false).
        let f_dev_held = make_finding(
            "npm cache",
            "/c/npm-cache",
            4 * GIB,
            Confidence::Verified,
            Action::DeleteNow,
            false,
            Some("npm-cache"),
        );
        assert!(
            f_dev_held.hold().is_some(),
            "npm-cache must be held under DECISION_28 = false"
        );
        // Admin-only held rule.
        let f_admin_held = make_finding(
            "Windows Update downloads",
            "/c/Windows/SoftwareDistribution/Download",
            3 * GIB,
            Confidence::Verified,
            Action::DeleteNow,
            false,
            Some("update-downloads"),
        );
        assert!(f_admin_held.hold().is_some());

        let f_possible = make_finding(
            "OldApp leftover",
            "/c/Users/Alice/AppData/Local/OldApp",
            5 * GIB,
            Confidence::Possible,
            Action::Recycle,
            false,
            Some("leftover"),
        );

        let findings = [
            FindingInput {
                index: 0,
                finding: &f_safe,
                selectable: true,
                already_cleaned: false,
            },
            FindingInput {
                index: 1,
                finding: &f_opt_in,
                selectable: true,
                already_cleaned: false,
            },
            FindingInput {
                index: 2,
                finding: &f_dev_held,
                selectable: false,
                already_cleaned: false,
            },
            FindingInput {
                index: 3,
                finding: &f_admin_held,
                selectable: false,
                already_cleaned: false,
            },
            FindingInput {
                index: 4,
                finding: &f_possible,
                selectable: true,
                already_cleaned: false,
            },
        ];

        let plan = build_plan(&PlanInput {
            target_bytes: 20 * GIB,
            drive_root: Path::new("/c"),
            findings: &findings,
            managed: &[],
            apps: &[],
            tree: &DirNode::default(),
        });

        assert_eq!(plan.safe_finding_indices, vec![0]);
        assert_eq!(plan.safe_now_bytes, GIB);
        assert_eq!(plan.safe_recycle_bytes, 0);
        assert_eq!(plan.shortfall_bytes, 19 * GIB);

        let tier2_titles: Vec<&str> = plan
            .items
            .iter()
            .filter(|it| it.tier == PlanTier::VerifiedOptInOrHeld)
            .map(|it| it.title.as_str())
            .collect();
        assert_eq!(
            tier2_titles,
            vec!["Crash dumps", "npm cache", "Windows Update downloads"]
        );

        let tier3_titles: Vec<&str> = plan
            .items
            .iter()
            .filter(|it| it.tier == PlanTier::UncertainOrManual)
            .map(|it| it.title.as_str())
            .collect();
        assert_eq!(tier3_titles, vec!["OldApp leftover"]);
    }

    #[test]
    fn kept_personal_data_is_excluded_from_reclaimable_bytes() {
        let mut f_leftover = make_finding(
            "OldGame leftover",
            "/c/Users/Alice/AppData/Local/OldGame",
            3 * GIB,
            Confidence::Possible,
            Action::Recycle,
            false,
            Some("leftover"),
        );
        f_leftover.personal.push(PersonalData {
            label: "Saved games".into(),
            path: PathBuf::from("/c/Users/Alice/AppData/Local/OldGame/Saves"),
            bytes: 2 * GIB,
        });

        let mut f_all_personal = make_finding(
            "NotesApp leftover",
            "/c/Users/Alice/AppData/Local/NotesApp",
            GIB,
            Confidence::Possible,
            Action::Recycle,
            false,
            Some("leftover"),
        );
        f_all_personal.personal.push(PersonalData {
            label: "Documents".into(),
            path: PathBuf::from("/c/Users/Alice/AppData/Local/NotesApp/Docs"),
            bytes: GIB,
        });

        let findings = [
            FindingInput {
                index: 0,
                finding: &f_leftover,
                selectable: true,
                already_cleaned: false,
            },
            FindingInput {
                index: 1,
                finding: &f_all_personal,
                selectable: true,
                already_cleaned: false,
            },
        ];

        let plan = build_plan(&PlanInput {
            target_bytes: 5 * GIB,
            drive_root: Path::new("/c"),
            findings: &findings,
            managed: &[],
            apps: &[],
            tree: &DirNode::default(),
        });

        assert!(plan.safe_finding_indices.is_empty());
        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].title, "OldGame leftover");
        assert_eq!(plan.items[0].bytes, GIB);
    }

    #[test]
    fn folder_guidance_deducts_overlapping_findings_and_apps_without_double_counting() {
        let f_cache = make_finding(
            "Steam shader cache",
            "/c/Games/Steam/shadercache",
            2 * GIB,
            Confidence::Verified,
            Action::DeleteNow,
            true,
            Some("steam-shaders"),
        );
        let findings = [FindingInput {
            index: 0,
            finding: &f_cache,
            selectable: true,
            already_cleaned: false,
        }];
        let apps = [AppInput {
            name: "BigGame".into(),
            install_folder: PathBuf::from("/c/Games/BigGame"),
            bytes: 5 * GIB,
            unreadable: false,
        }];
        let tree = DirNode {
            name: "/c".into(),
            bytes: 20 * GIB,
            children: vec![
                // Contains both Steam shader cache (2 GB) and BigGame (5 GB) -> 3 GB net remaining.
                DirNode {
                    name: "Games".into(),
                    bytes: 10 * GIB,
                    ..Default::default()
                },
                // Fully covered by Windows.old managed entry -> skipped.
                DirNode {
                    name: "Windows.old".into(),
                    bytes: 4 * GIB,
                    ..Default::default()
                },
                // Users expands into profile subfolders, skipping AppData.
                DirNode {
                    name: "Users".into(),
                    bytes: 6 * GIB,
                    children: vec![DirNode {
                        name: "Alice".into(),
                        bytes: 6 * GIB,
                        children: vec![
                            DirNode {
                                name: "Videos".into(),
                                bytes: 4 * GIB,
                                ..Default::default()
                            },
                            DirNode {
                                name: "AppData".into(),
                                bytes: 2 * GIB,
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let managed = [ManagedInput {
            name: "Previous Windows",
            consequence: "Removing it gives up going back to the last Windows version.",
            bytes: 4 * GIB,
            path: Some(PathBuf::from("/c/Windows.old")),
            action: PlanAction::OpenManagedTool(WinTool::StorageSettings),
        }];

        let plan = build_plan(&PlanInput {
            target_bytes: 20 * GIB,
            drive_root: Path::new("/c"),
            findings: &findings,
            managed: &managed,
            apps: &apps,
            tree: &tree,
        });

        let folders: Vec<(&str, u64)> = plan
            .items
            .iter()
            .filter(|it| it.badge == "Large folder")
            .map(|it| (it.title.as_str(), it.bytes))
            .collect();

        // Videos = 4 GB, Games = 10 - 2 - 5 = 3 GB. Neither AppData nor Windows.old appears.
        assert_eq!(folders.len(), 2);
        assert!(folders[0].0.ends_with("Videos"));
        assert_eq!(folders[0].1, 4 * GIB);
        assert_eq!(folders[1], ("Games", 3 * GIB));
    }

    #[test]
    fn summary_separates_delete_now_and_recycle_bytes_with_shortfall() {
        let f_del = make_finding(
            "Thumbnails",
            "/c/Explorer",
            2 * GIB,
            Confidence::Verified,
            Action::DeleteNow,
            true,
            Some("thumbnails"),
        );
        let f_rec = make_finding(
            "User temp",
            "/c/Temp",
            GIB,
            Confidence::Verified,
            Action::Recycle,
            true,
            Some("user-temp"),
        );
        let findings = [
            FindingInput {
                index: 0,
                finding: &f_del,
                selectable: true,
                already_cleaned: false,
            },
            FindingInput {
                index: 1,
                finding: &f_rec,
                selectable: true,
                already_cleaned: false,
            },
        ];

        let plan = build_plan(&PlanInput {
            target_bytes: 10 * GIB,
            drive_root: Path::new("/c"),
            findings: &findings,
            managed: &[],
            apps: &[],
            tree: &DirNode::default(),
        });

        assert_eq!(plan.safe_now_bytes, 2 * GIB);
        assert_eq!(plan.safe_recycle_bytes, GIB);
        assert_eq!(plan.covered_bytes, 3 * GIB);
        assert_eq!(plan.shortfall_bytes, 7 * GIB);
        let summary = format_summary(&plan);
        assert!(summary.contains("2.00\u{a0}GB now"));
        assert!(summary.contains("1.00\u{a0}GB to the Recycle Bin"));
        assert!(summary.contains("empty the Bin"));
        assert!(summary.contains("7.00\u{a0}GB short"));
    }

    mod recycle_bin_filtering {
        use super::*;

        #[test]
        fn recycle_bin_folder_is_not_listed_beside_managed_recycle_bin() {
            let tree = DirNode {
                name: "/c".into(),
                bytes: 11 * GIB,
                children: vec![
                    DirNode {
                        name: "$Recycle.Bin".into(),
                        bytes: 4 * GIB,
                        ..Default::default()
                    },
                    DirNode {
                        name: "$recycle.bin".into(),
                        bytes: GIB,
                        ..Default::default()
                    },
                    DirNode {
                        name: "Games".into(),
                        bytes: 6 * GIB,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            };
            let managed = [ManagedInput {
                name: "Recycle Bin",
                consequence: "Emptying the Recycle Bin permanently removes files already in it.",
                bytes: 4 * GIB,
                path: None,
                action: PlanAction::OpenManagedTool(WinTool::RecycleBin),
            }];

            let plan = build_plan(&PlanInput {
                target_bytes: 20 * GIB,
                drive_root: Path::new("/c"),
                findings: &[],
                managed: &managed,
                apps: &[],
                tree: &tree,
            });

            let recycle_rows: Vec<&PlanItem> = plan
                .items
                .iter()
                .filter(|it| it.title.eq_ignore_ascii_case("Recycle Bin"))
                .collect();
            assert_eq!(recycle_rows.len(), 1);
            assert_eq!(recycle_rows[0].badge, "Windows");
            assert_eq!(recycle_rows[0].bytes, 4 * GIB);

            assert!(
                !plan
                    .items
                    .iter()
                    .any(|it| it.title.eq_ignore_ascii_case("$Recycle.Bin")),
                "$Recycle.Bin should never be listed alongside Recycle Bin: {:?}",
                plan.items
                    .iter()
                    .map(|it| (&it.title, it.badge, it.bytes))
                    .collect::<Vec<_>>()
            );

            let folders: Vec<(&str, u64)> = plan
                .items
                .iter()
                .filter(|it| it.badge == "Large folder")
                .map(|it| (it.title.as_str(), it.bytes))
                .collect();
            assert_eq!(folders, vec![("Games", 6 * GIB)]);
        }
    }

    mod overlap_deduction {
        use super::*;

        #[test]
        fn nested_app_and_cache_deducted_once_regardless_of_order() {
            // Order 1: cache finding (Tier 1, added to covered_paths first) sits inside
            // installed app (Tier 3c, added to covered_paths second).
            let f_cache = make_finding(
                "Steam shader cache",
                "/c/Program Files (x86)/Steam/shadercache",
                4 * GIB,
                Confidence::Verified,
                Action::DeleteNow,
                true,
                Some("steam-shaders"),
            );
            let findings_cache_first = [FindingInput {
                index: 0,
                finding: &f_cache,
                selectable: true,
                already_cleaned: false,
            }];
            let apps_outer = [AppInput {
                name: "Steam".into(),
                install_folder: PathBuf::from("/c/Program Files (x86)/Steam"),
                bytes: 20 * GIB,
                unreadable: false,
            }];
            let tree = DirNode {
                name: "/c".into(),
                bytes: 30 * GIB,
                children: vec![DirNode {
                    name: "Program Files (x86)".into(),
                    bytes: 30 * GIB,
                    ..Default::default()
                }],
                ..Default::default()
            };

            let plan_cache_first = build_plan(&PlanInput {
                target_bytes: 50 * GIB,
                drive_root: Path::new("/c"),
                findings: &findings_cache_first,
                managed: &[],
                apps: &apps_outer,
                tree: &tree,
            });
            let folders_cache_first: Vec<(&str, u64)> = plan_cache_first
                .items
                .iter()
                .filter(|it| it.badge == "Large folder")
                .map(|it| (it.title.as_str(), it.bytes))
                .collect();
            assert_eq!(
                folders_cache_first,
                vec![("Program Files (x86)", 10 * GIB)],
                "cache inside app must not be subtracted twice when cache comes first"
            );

            // Order 2: outer path (Tier 1 finding, added first) contains inner path
            // (Tier 3c app, added second).
            let f_outer = make_finding(
                "Steam folder",
                "/c/Program Files (x86)/Steam",
                20 * GIB,
                Confidence::Verified,
                Action::DeleteNow,
                true,
                Some("steam-shaders"),
            );
            let findings_outer_first = [FindingInput {
                index: 0,
                finding: &f_outer,
                selectable: true,
                already_cleaned: false,
            }];
            let apps_inner = [AppInput {
                name: "Steam Subtool".into(),
                install_folder: PathBuf::from("/c/Program Files (x86)/Steam/shadercache"),
                bytes: 4 * GIB,
                unreadable: false,
            }];

            let plan_outer_first = build_plan(&PlanInput {
                target_bytes: 50 * GIB,
                drive_root: Path::new("/c"),
                findings: &findings_outer_first,
                managed: &[],
                apps: &apps_inner,
                tree: &tree,
            });
            let folders_outer_first: Vec<(&str, u64)> = plan_outer_first
                .items
                .iter()
                .filter(|it| it.badge == "Large folder")
                .map(|it| (it.title.as_str(), it.bytes))
                .collect();
            assert_eq!(
                folders_outer_first,
                vec![("Program Files (x86)", 10 * GIB)],
                "inner path must not be subtracted twice when outer path comes first"
            );
        }

        #[test]
        fn multi_path_item_spanning_two_folders_deducts_only_each_folders_part() {
            let mut f_shared = make_finding(
                "Shared cache",
                "/c/Games/SharedCache",
                5 * GIB,
                Confidence::Verified,
                Action::DeleteNow,
                true,
                Some("steam-shaders"),
            );
            f_shared.paths.push(PathBuf::from("/c/Work/SharedCache"));

            let findings = [FindingInput {
                index: 0,
                finding: &f_shared,
                selectable: true,
                already_cleaned: false,
            }];
            let tree = DirNode {
                name: "/c".into(),
                bytes: 20 * GIB,
                children: vec![
                    DirNode {
                        name: "Games".into(),
                        bytes: 10 * GIB,
                        children: vec![DirNode {
                            name: "SharedCache".into(),
                            bytes: 2 * GIB,
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                    DirNode {
                        name: "Work".into(),
                        bytes: 10 * GIB,
                        children: vec![DirNode {
                            name: "SharedCache".into(),
                            bytes: 3 * GIB,
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                ],
                ..Default::default()
            };

            let plan = build_plan(&PlanInput {
                target_bytes: 30 * GIB,
                drive_root: Path::new("/c"),
                findings: &findings,
                managed: &[],
                apps: &[],
                tree: &tree,
            });

            let folders: Vec<(&str, u64)> = plan
                .items
                .iter()
                .filter(|it| it.badge == "Large folder")
                .map(|it| (it.title.as_str(), it.bytes))
                .collect();
            assert_eq!(folders, vec![("Games", 8 * GIB), ("Work", 7 * GIB)]);
        }

        #[test]
        fn sibling_folders_with_common_prefix_stay_apart() {
            let mut f_multi = make_finding(
                "Prefix cache",
                "/c/Foo/Cache",
                5 * GIB,
                Confidence::Verified,
                Action::DeleteNow,
                true,
                Some("steam-shaders"),
            );
            f_multi.paths.push(PathBuf::from("/c/Foobar/Cache"));

            let findings = [FindingInput {
                index: 0,
                finding: &f_multi,
                selectable: true,
                already_cleaned: false,
            }];
            let apps = [AppInput {
                name: "FoobarApp".into(),
                install_folder: PathBuf::from("/c/Foobar"),
                bytes: 12 * GIB,
                unreadable: false,
            }];
            let tree = DirNode {
                name: "/c".into(),
                bytes: 22 * GIB,
                children: vec![
                    DirNode {
                        name: "Foo".into(),
                        bytes: 10 * GIB,
                        children: vec![DirNode {
                            name: "Cache".into(),
                            bytes: 2 * GIB,
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                    DirNode {
                        name: "Foobar".into(),
                        bytes: 12 * GIB,
                        children: vec![DirNode {
                            name: "Cache".into(),
                            bytes: 3 * GIB,
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                ],
                ..Default::default()
            };

            let plan = build_plan(&PlanInput {
                target_bytes: 30 * GIB,
                drive_root: Path::new("/c"),
                findings: &findings,
                managed: &[],
                apps: &apps,
                tree: &tree,
            });

            let folders: Vec<(&str, u64)> = plan
                .items
                .iter()
                .filter(|it| it.badge == "Large folder")
                .map(|it| (it.title.as_str(), it.bytes))
                .collect();
            // Foobar is fully covered by FoobarApp; Foo only deducts its own 2 GB Cache.
            assert_eq!(folders, vec![("Foo", 8 * GIB)]);
        }

        #[test]
        fn missing_tree_node_on_partial_multi_path_overlap_subtracts_nothing() {
            let mut f_shared = make_finding(
                "Cross-folder cache",
                "/c/Games/MissingNode",
                5 * GIB,
                Confidence::Verified,
                Action::DeleteNow,
                true,
                Some("steam-shaders"),
            );
            f_shared.paths.push(PathBuf::from("/c/Work/PresentNode"));

            let findings = [FindingInput {
                index: 0,
                finding: &f_shared,
                selectable: true,
                already_cleaned: false,
            }];
            let tree = DirNode {
                name: "/c".into(),
                bytes: 20 * GIB,
                children: vec![
                    DirNode {
                        name: "Games".into(),
                        bytes: 10 * GIB,
                        // MissingNode intentionally absent from the scanned tree.
                        ..Default::default()
                    },
                    DirNode {
                        name: "Work".into(),
                        bytes: 10 * GIB,
                        children: vec![DirNode {
                            name: "PresentNode".into(),
                            bytes: 3 * GIB,
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                ],
                ..Default::default()
            };

            let plan = build_plan(&PlanInput {
                target_bytes: 30 * GIB,
                drive_root: Path::new("/c"),
                findings: &findings,
                managed: &[],
                apps: &[],
                tree: &tree,
            });

            let folders: Vec<(&str, u64)> = plan
                .items
                .iter()
                .filter(|it| it.badge == "Large folder")
                .map(|it| (it.title.as_str(), it.bytes))
                .collect();
            assert_eq!(folders, vec![("Games", 10 * GIB), ("Work", 7 * GIB)]);
        }
    }
}
