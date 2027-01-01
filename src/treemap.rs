//! Pure, read-only squarified treemap layout engine operating on Mopper's
//! in-memory `DirNode` tree and `DriveState::root_files` with zero disk I/O.
//!
//! Produces deterministic, non-overlapping rectangles in local `(0..w, 0..h)`
//! coordinates so the UI can cache layouts by data revision and canvas size
//! without recomputing on scroll or unchanged frames.

use crate::model::DirNode;
use eframe::egui::{Pos2, Rect, Vec2};

/// Minimum interactive target size (logical px, WCAG 2.2 SC 2.5.8).
/// Every clickable folder block meets this in both width and height whenever
/// the bounding box itself is at least `MIN_TARGET` on both axes.
pub const MIN_TARGET: f32 = 24.0;

/// Maximum number of top-level items before folding the tail into *Other*.
const MAX_TOP_LEVEL_ITEMS: usize = 24;

/// Maximum recursive subdivision depth (`0` = top-level, `1` = child, `2` = grandchild).
const MAX_SUBDIVIDE_DEPTH: u8 = 2;

/// Minimum width and height (logical px) a folder rectangle must have before
/// considering subdividing it into its major child folders.
const SUBDIVIDE_MIN_W: f32 = 240.0;
const SUBDIVIDE_MIN_H: f32 = 100.0;

/// Kind of treemap block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockKind {
    /// A real folder in `DriveState::tree`, clickable to open in *Inspected folder*.
    Folder {
        /// Path segments relative to the drive root (e.g. `["Users", "Alice"]`).
        rel_path: Vec<String>,
    },
    /// A large file directly in the drive root (e.g. `pagefile.sys`), non-clickable.
    RootFile,
    /// Folded small folders/files below the display threshold, non-clickable.
    Other {
        /// Number of folded folders and root files combined into this block.
        folded_count: usize,
    },
}

/// One non-overlapping rectangle in a computed treemap.
#[derive(Clone, Debug, PartialEq)]
pub struct TreemapBlock {
    /// Short name shown inside the block (e.g. `"Alice"`, `"Windows"`, `"Other"`).
    pub name: String,
    /// Full display path for tooltips and screen readers (e.g. `"Users / Alice"`).
    pub display_path: String,
    pub kind: BlockKind,
    pub bytes: u64,
    /// File count for folders; `None` for root files and *Other*.
    pub files: Option<u64>,
    /// Unreadable folders inside this subtree (`> 0` means `bytes` is a lower bound `≥`).
    pub unreadable: u32,
    /// Depth in the drive tree (`0` = top-level, `1` = child, `2` = grandchild).
    pub depth: u8,
    /// Deterministic size rank (`0` = largest block), used for Water palette shading.
    pub rank: usize,
    /// Share of the drive's total scanned bytes (`0.0..=1.0`).
    pub share: f32,
    /// Local rectangle within `0..width`, `0..height`.
    pub rect: Rect,
}

/// Result of laying out a drive's in-memory folder tree into a bounding box.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TreemapLayout {
    pub blocks: Vec<TreemapBlock>,
    pub total_bytes: u64,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone)]
struct Item<'a> {
    name: String,
    display_path: String,
    kind: BlockKind,
    bytes: u64,
    files: Option<u64>,
    unreadable: u32,
    depth: u8,
    node: Option<&'a DirNode>,
}

/// Computes a deterministic squarified treemap layout from `tree` and
/// `root_files` inside a local rectangle of size `(width, height)`.
///
/// Never reads from disk. Returns an empty layout if `tree` has no bytes or
/// either dimension is `< 1.0`.
pub fn layout(
    tree: &DirNode,
    root_files: &[(String, u64)],
    width: f32,
    height: f32,
) -> TreemapLayout {
    if !width.is_finite() || !height.is_finite() || width < 1.0 || height < 1.0 {
        return TreemapLayout::default();
    }

    let children_sum: u64 = tree
        .children
        .iter()
        .fold(0u64, |acc, c| acc.saturating_add(c.bytes));
    let root_files_sum: u64 = root_files
        .iter()
        .fold(0u64, |acc, (_, b)| acc.saturating_add(*b));
    let known_sum = children_sum.saturating_add(root_files_sum);
    let total_bytes = tree.bytes.max(known_sum);
    if total_bytes == 0 {
        return TreemapLayout {
            blocks: Vec::new(),
            total_bytes: 0,
            width,
            height,
        };
    }

    let mut items: Vec<Item<'_>> =
        Vec::with_capacity(tree.children.len().saturating_add(root_files.len()));
    let mut included_unreadable = 0u32;
    let mut skipped_zero_unreadable = 0u32;

    for child in &tree.children {
        if child.bytes == 0 {
            skipped_zero_unreadable = skipped_zero_unreadable.saturating_add(child.unreadable);
            continue;
        }
        included_unreadable = included_unreadable.saturating_add(child.unreadable);
        items.push(Item {
            name: child.name.clone(),
            display_path: child.name.clone(),
            kind: BlockKind::Folder {
                rel_path: vec![child.name.clone()],
            },
            bytes: child.bytes,
            files: Some(child.files),
            unreadable: child.unreadable,
            depth: 0,
            node: Some(child),
        });
    }

    for (name, bytes) in root_files {
        if *bytes == 0 {
            continue;
        }
        items.push(Item {
            name: name.clone(),
            display_path: name.clone(),
            kind: BlockKind::RootFile,
            bytes: *bytes,
            files: None,
            unreadable: 0,
            depth: 0,
            node: None,
        });
    }

    let base_other_bytes = total_bytes.saturating_sub(known_sum);
    let base_other_unreadable = tree
        .unreadable
        .saturating_sub(included_unreadable)
        .max(skipped_zero_unreadable);
    let bounds = Rect::from_min_size(Pos2::ZERO, Vec2::new(width, height));

    let laid_out = layout_level(
        items,
        LevelParams {
            other_bytes: base_other_bytes,
            other_unreadable: base_other_unreadable,
            other_name: "Other",
            other_display_path: "Other",
            bounds,
            depth: 0,
            max_items: MAX_TOP_LEVEL_ITEMS,
        },
    );

    let mut blocks = Vec::with_capacity(laid_out.len());
    for (item, rect) in laid_out {
        expand_or_push(item, rect, total_bytes, &mut blocks);
    }

    // Assign deterministic size rank across all emitted blocks (largest first).
    let mut order: Vec<usize> = (0..blocks.len()).collect();
    order.sort_by(|&a, &b| {
        blocks[b]
            .bytes
            .cmp(&blocks[a].bytes)
            .then_with(|| blocks[a].display_path.cmp(&blocks[b].display_path))
    });
    for (rank, idx) in order.into_iter().enumerate() {
        blocks[idx].rank = rank;
    }

    TreemapLayout {
        blocks,
        total_bytes,
        width,
        height,
    }
}

fn expand_or_push<'a>(
    item: Item<'a>,
    rect: Rect,
    drive_total_bytes: u64,
    out: &mut Vec<TreemapBlock>,
) {
    if item.depth < MAX_SUBDIVIDE_DEPTH
        && rect.width() >= SUBDIVIDE_MIN_W
        && rect.height() >= SUBDIVIDE_MIN_H
    {
        if let (BlockKind::Folder { rel_path }, Some(node)) = (&item.kind, item.node) {
            if let Some(sub_items) = try_subdivide_folder(node, rel_path, &item, rect) {
                for (sub_item, sub_rect) in sub_items {
                    expand_or_push(sub_item, sub_rect, drive_total_bytes, out);
                }
                return;
            }
        }
    }

    let share = if drive_total_bytes == 0 {
        0.0
    } else {
        ((item.bytes as f64 / drive_total_bytes as f64) as f32).clamp(0.0, 1.0)
    };

    out.push(TreemapBlock {
        name: item.name,
        display_path: item.display_path,
        kind: item.kind,
        bytes: item.bytes,
        files: item.files,
        unreadable: item.unreadable,
        depth: item.depth,
        rank: 0,
        share,
        rect,
    });
}

fn try_subdivide_folder<'a>(
    node: &'a DirNode,
    parent_rel_path: &[String],
    parent_item: &Item<'a>,
    bounds: Rect,
) -> Option<Vec<(Item<'a>, Rect)>> {
    let mut children: Vec<Item<'a>> = Vec::with_capacity(node.children.len());
    let mut children_sum = 0u64;
    let mut included_unreadable = 0u32;
    let mut skipped_zero_unreadable = 0u32;
    let next_depth = parent_item.depth.saturating_add(1);

    for child in &node.children {
        if child.bytes == 0 {
            skipped_zero_unreadable = skipped_zero_unreadable.saturating_add(child.unreadable);
            continue;
        }
        children_sum = children_sum.saturating_add(child.bytes);
        included_unreadable = included_unreadable.saturating_add(child.unreadable);
        let mut rel_path = Vec::with_capacity(parent_rel_path.len() + 1);
        rel_path.extend_from_slice(parent_rel_path);
        rel_path.push(child.name.clone());
        let display_path = format!("{} / {}", parent_item.display_path, child.name);
        children.push(Item {
            name: child.name.clone(),
            display_path,
            kind: BlockKind::Folder { rel_path },
            bytes: child.bytes,
            files: Some(child.files),
            unreadable: child.unreadable,
            depth: next_depth,
            node: Some(child),
        });
    }

    if children.is_empty() {
        return None;
    }

    let base_other_bytes = node.bytes.saturating_sub(children_sum);
    let base_other_unreadable = node
        .unreadable
        .saturating_sub(included_unreadable)
        .max(skipped_zero_unreadable);
    let other_display = format!("Other in {}", parent_item.display_path);
    let laid_out = layout_level(
        children,
        LevelParams {
            other_bytes: base_other_bytes,
            other_unreadable: base_other_unreadable,
            other_name: "Other",
            other_display_path: &other_display,
            bounds,
            depth: next_depth,
            max_items: 12,
        },
    );

    if base_other_unreadable > 0
        && !laid_out
            .iter()
            .any(|(it, _)| matches!(it.kind, BlockKind::Other { .. }))
    {
        return None;
    }

    // Only keep subdivision if it yields at least two usable blocks and at
    // least one clickable child folder, with every clickable block meeting
    // MIN_TARGET.
    let folder_count = laid_out
        .iter()
        .filter(|(it, _)| matches!(it.kind, BlockKind::Folder { .. }))
        .count();
    if laid_out.len() < 2 || folder_count == 0 {
        return None;
    }
    let all_clickable_ok = laid_out.iter().all(|(it, r)| {
        !matches!(it.kind, BlockKind::Folder { .. })
            || (r.width() >= MIN_TARGET && r.height() >= MIN_TARGET)
    });
    if !all_clickable_ok {
        return None;
    }
    Some(laid_out)
}

struct LevelParams<'a> {
    other_bytes: u64,
    other_unreadable: u32,
    other_name: &'a str,
    other_display_path: &'a str,
    bounds: Rect,
    depth: u8,
    max_items: usize,
}

fn layout_level<'a>(mut items: Vec<Item<'a>>, params: LevelParams<'_>) -> Vec<(Item<'a>, Rect)> {
    let LevelParams {
        mut other_bytes,
        mut other_unreadable,
        other_name,
        other_display_path,
        bounds,
        depth,
        max_items,
    } = params;
    // Deterministic sort: largest bytes first, then case-insensitive name, then exact name.
    items.sort_by(|a, b| {
        b.bytes
            .cmp(&a.bytes)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut folded_count: usize = 0;

    // Cap the maximum number of items by folding the tail into Other.
    if items.len() > max_items {
        for dropped in items.drain(max_items..) {
            other_bytes = other_bytes.saturating_add(dropped.bytes);
            other_unreadable = other_unreadable.saturating_add(dropped.unreadable);
            folded_count += 1;
        }
    }

    let can_enforce_min_target = bounds.width() >= MIN_TARGET && bounds.height() >= MIN_TARGET;
    let total_area = bounds.width() * bounds.height();
    let total_bytes: u64 = items
        .iter()
        .fold(other_bytes, |acc, it| acc.saturating_add(it.bytes));

    // Pre-fold obviously tiny items whose theoretical area is smaller than MIN_TARGET^2.
    if can_enforce_min_target && total_bytes > 0 {
        let min_area = MIN_TARGET * MIN_TARGET;
        while items.len() > 1 {
            let last = items.last().expect("items has > 1 element");
            let est_area = (last.bytes as f64 / total_bytes as f64) as f32 * total_area;
            if est_area < min_area {
                let dropped = items.pop().expect("items non-empty");
                other_bytes = other_bytes.saturating_add(dropped.bytes);
                other_unreadable = other_unreadable.saturating_add(dropped.unreadable);
                folded_count += 1;
            } else {
                break;
            }
        }
    }

    // Iteratively squarify and fold the smallest non-Other item if any
    // non-Other block falls below MIN_TARGET on either axis.
    loop {
        let mut combined: Vec<Item<'a>> = items.clone();
        if other_bytes > 0 {
            combined.push(Item {
                name: other_name.to_string(),
                display_path: other_display_path.to_string(),
                kind: BlockKind::Other { folded_count },
                bytes: other_bytes,
                files: None,
                unreadable: other_unreadable,
                depth,
                node: None,
            });
            // Keep descending order for squarification quality.
            combined.sort_by(|a, b| {
                b.bytes
                    .cmp(&a.bytes)
                    .then_with(|| {
                        let a_other = matches!(a.kind, BlockKind::Other { .. });
                        let b_other = matches!(b.kind, BlockKind::Other { .. });
                        a_other.cmp(&b_other)
                    })
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                    .then_with(|| a.name.cmp(&b.name))
            });
        }

        if combined.is_empty() {
            return Vec::new();
        }

        let rects = squarify(&combined, bounds);

        if !can_enforce_min_target || items.is_empty() {
            return combined.into_iter().zip(rects).collect();
        }

        let has_undersized = combined.iter().zip(rects.iter()).any(|(it, r)| {
            !matches!(it.kind, BlockKind::Other { .. })
                && (r.width() < MIN_TARGET || r.height() < MIN_TARGET)
        });

        if !has_undersized {
            return combined.into_iter().zip(rects).collect();
        }

        // Fold the smallest remaining non-Other item into Other and retry.
        if let Some(dropped) = items.pop() {
            other_bytes = other_bytes.saturating_add(dropped.bytes);
            other_unreadable = other_unreadable.saturating_add(dropped.unreadable);
            folded_count += 1;
        } else {
            return combined.into_iter().zip(rects).collect();
        }
    }
}

/// Squarified treemap layout (Bruls, Huizing, van Wijk 2000).
/// Expects `items` sorted descending by `bytes` with all `bytes > 0`.
fn squarify(items: &[Item<'_>], bounds: Rect) -> Vec<Rect> {
    let n = items.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![bounds];
    }

    let total_bytes: f64 = items.iter().map(|i| i.bytes as f64).sum();
    if total_bytes <= 0.0 {
        return vec![bounds; n];
    }

    let total_area = (bounds.width() as f64) * (bounds.height() as f64);
    let areas: Vec<f64> = items
        .iter()
        .map(|i| (i.bytes as f64 / total_bytes) * total_area)
        .collect();

    let mut out = vec![Rect::NOTHING; n];
    let mut rem = bounds;
    let mut idx = 0usize;

    while idx < n {
        let short_side = (rem.width().min(rem.height()) as f64).max(1e-6);
        let mut row_end = idx + 1;
        let mut row_sum = areas[idx];
        let mut best_worst = worst_aspect(row_sum, areas[idx], areas[idx], short_side);

        while row_end < n {
            let next_sum = row_sum + areas[row_end];
            // Since `areas` is sorted descending, max is `areas[idx]` and min is `areas[row_end]`.
            let next_worst = worst_aspect(next_sum, areas[idx], areas[row_end], short_side);
            if next_worst <= best_worst {
                row_sum = next_sum;
                best_worst = next_worst;
                row_end += 1;
            } else {
                break;
            }
        }

        let is_last_row = row_end == n;
        let horizontal_split = rem.width() >= rem.height();

        if horizontal_split {
            // Lay out a vertical column strip on the left side of `rem`.
            let strip_w = if is_last_row {
                rem.width()
            } else {
                ((row_sum / (rem.height() as f64).max(1e-6)) as f32).clamp(0.0, rem.width())
            };
            let x0 = rem.min.x;
            let x1 = (x0 + strip_w).min(rem.max.x);
            let mut y = rem.min.y;
            for i in idx..row_end {
                let y1 = if i + 1 == row_end {
                    rem.max.y
                } else {
                    let frac = if row_sum > 0.0 {
                        areas[i] / row_sum
                    } else {
                        1.0 / ((row_end - idx) as f64)
                    };
                    (y + (rem.height() as f64 * frac) as f32).min(rem.max.y)
                };
                out[i] = Rect::from_min_max(Pos2::new(x0, y), Pos2::new(x1, y1));
                y = y1;
            }
            rem.min.x = x1;
        } else {
            // Lay out a horizontal row strip on the top side of `rem`.
            let strip_h = if is_last_row {
                rem.height()
            } else {
                ((row_sum / (rem.width() as f64).max(1e-6)) as f32).clamp(0.0, rem.height())
            };
            let y0 = rem.min.y;
            let y1 = (y0 + strip_h).min(rem.max.y);
            let mut x = rem.min.x;
            for i in idx..row_end {
                let x1 = if i + 1 == row_end {
                    rem.max.x
                } else {
                    let frac = if row_sum > 0.0 {
                        areas[i] / row_sum
                    } else {
                        1.0 / ((row_end - idx) as f64)
                    };
                    (x + (rem.width() as f64 * frac) as f32).min(rem.max.x)
                };
                out[i] = Rect::from_min_max(Pos2::new(x, y0), Pos2::new(x1, y1));
                x = x1;
            }
            rem.min.y = y1;
        }

        idx = row_end;
    }

    out
}

#[inline]
fn worst_aspect(row_sum: f64, max_area: f64, min_area: f64, short_side: f64) -> f64 {
    if min_area <= 0.0 || row_sum <= 0.0 {
        return f64::INFINITY;
    }
    let s2 = row_sum * row_sum;
    let w2 = short_side * short_side;
    let a = (w2 * max_area) / s2;
    let b = s2 / (w2 * min_area);
    a.max(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str, bytes: u64, files: u64, children: Vec<DirNode>) -> DirNode {
        let child_sum: u64 = children.iter().map(|c| c.bytes).sum();
        DirNode {
            name: name.to_string(),
            bytes,
            files,
            other_bytes: bytes.saturating_sub(child_sum),
            children,
            ..Default::default()
        }
    }

    fn assert_non_overlapping_within_bounds(layout: &TreemapLayout) {
        let bounds = Rect::from_min_size(Pos2::ZERO, Vec2::new(layout.width, layout.height));
        const EPS: f32 = 1e-3;
        for b in &layout.blocks {
            assert!(
                b.rect.min.x >= bounds.min.x - EPS
                    && b.rect.min.y >= bounds.min.y - EPS
                    && b.rect.max.x <= bounds.max.x + EPS
                    && b.rect.max.y <= bounds.max.y + EPS,
                "block {:?} rect {:?} escapes bounds {:?}",
                b.display_path,
                b.rect,
                bounds
            );
            assert!(
                b.rect.width() >= 0.0 && b.rect.height() >= 0.0,
                "block {:?} has negative size {:?}",
                b.display_path,
                b.rect
            );
        }
        for i in 0..layout.blocks.len() {
            for j in (i + 1)..layout.blocks.len() {
                let a = layout.blocks[i].rect;
                let b = layout.blocks[j].rect;
                let inter = a.intersect(b);
                let overlap_w = inter.width();
                let overlap_h = inter.height();
                assert!(
                    overlap_w <= EPS || overlap_h <= EPS,
                    "blocks {:?} ({a:?}) and {:?} ({b:?}) overlap by ({overlap_w}, {overlap_h})",
                    layout.blocks[i].display_path,
                    layout.blocks[j].display_path
                );
            }
        }
    }

    #[test]
    fn empty_tree_and_zero_bounds_produce_empty_layout() {
        let empty = DirNode::default();
        let l1 = layout(&empty, &[], 800.0, 220.0);
        assert!(l1.blocks.is_empty());
        assert_eq!(l1.total_bytes, 0);

        let single = dir("C:", 1000, 10, vec![dir("Windows", 1000, 10, vec![])]);
        assert!(layout(&single, &[], 0.0, 220.0).blocks.is_empty());
        assert!(layout(&single, &[], 800.0, 0.0).blocks.is_empty());
        assert!(layout(&single, &[], -10.0, 220.0).blocks.is_empty());
        assert!(layout(&single, &[], f32::NAN, 220.0).blocks.is_empty());
    }

    #[test]
    fn single_folder_fills_entire_bounds() {
        let tree = dir("C:", 50_000, 42, vec![dir("Users", 50_000, 42, vec![])]);
        let res = layout(&tree, &[], 800.0, 220.0);
        assert_eq!(res.blocks.len(), 1);
        let b = &res.blocks[0];
        assert_eq!(b.name, "Users");
        assert_eq!(
            b.kind,
            BlockKind::Folder {
                rel_path: vec!["Users".into()]
            }
        );
        assert_eq!(b.bytes, 50_000);
        assert_eq!(b.files, Some(42));
        assert!((b.share - 1.0).abs() < 1e-5);
        assert_eq!(
            b.rect,
            Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 220.0))
        );
        assert_non_overlapping_within_bounds(&res);
    }

    #[test]
    fn multi_folder_and_root_files_are_non_overlapping_and_proportional() {
        let tree = dir(
            "C:",
            200_000,
            500,
            vec![
                dir("Users", 100_000, 200, vec![]),
                dir("Windows", 50_000, 200, vec![]),
                dir("Program Files", 30_000, 100, vec![]),
            ],
        );
        let root_files = vec![("pagefile.sys".to_string(), 20_000)];
        let res = layout(&tree, &root_files, 800.0, 220.0);

        assert_eq!(res.blocks.len(), 4);
        assert_non_overlapping_within_bounds(&res);

        let total_area = 800.0 * 220.0;
        let sum_area: f32 = res.blocks.iter().map(|b| b.rect.area()).sum();
        assert!(
            (sum_area - total_area).abs() < 1.0,
            "blocks should tile bounds: got {sum_area} vs {total_area}"
        );

        let users = res.blocks.iter().find(|b| b.name == "Users").unwrap();
        assert!((users.rect.area() / total_area - 0.5).abs() < 0.02);

        let pf = res
            .blocks
            .iter()
            .find(|b| b.name == "pagefile.sys")
            .unwrap();
        assert_eq!(pf.kind, BlockKind::RootFile);
        assert_eq!(pf.files, None);
    }

    #[test]
    fn small_folders_fold_into_single_non_clickable_other_meeting_min_target() {
        let mut children = vec![
            dir("Users", 800_000, 1000, vec![]),
            dir("Windows", 150_000, 500, vec![]),
        ];
        // 40 tiny folders that would become unreadable slivers without folding.
        for i in 0..40 {
            children.push(dir(&format!("tiny_{i:02}"), 1_250, 3, vec![]));
        }
        let total: u64 = children.iter().map(|c| c.bytes).sum();
        let tree = dir("C:", total, 1620, children);

        let res = layout(&tree, &[], 800.0, 220.0);
        assert_non_overlapping_within_bounds(&res);

        let other_blocks: Vec<_> = res
            .blocks
            .iter()
            .filter(|b| matches!(b.kind, BlockKind::Other { .. }))
            .collect();
        assert_eq!(other_blocks.len(), 1, "expected a single Other block");
        assert_eq!(other_blocks[0].files, None);
        assert!(matches!(
            other_blocks[0].kind,
            BlockKind::Other { folded_count } if folded_count >= 40
        ));

        for b in &res.blocks {
            if matches!(b.kind, BlockKind::Folder { .. }) {
                assert!(
                    b.rect.width() >= MIN_TARGET && b.rect.height() >= MIN_TARGET,
                    "clickable folder {:?} is smaller than MIN_TARGET: {:?}",
                    b.display_path,
                    b.rect
                );
            }
        }
    }

    #[test]
    fn unreadable_counts_propagate_to_blocks_and_folded_other() {
        let mut locked = dir("System Volume Information", 500, 1, vec![]);
        locked.unreadable = 3;
        let mut windows = dir("Windows", 80_000, 100, vec![]);
        windows.unreadable = 2;
        let users = dir("Users", 120_000, 200, vec![]);

        let mut tree = dir("C:", 200_500, 301, vec![users, windows, locked]);
        tree.unreadable = 5;

        let res = layout(&tree, &[], 800.0, 220.0);
        assert_non_overlapping_within_bounds(&res);

        let win_block = res.blocks.iter().find(|b| b.name == "Windows").unwrap();
        assert_eq!(win_block.unreadable, 2);

        let other_block = res
            .blocks
            .iter()
            .find(|b| matches!(b.kind, BlockKind::Other { .. }))
            .expect("tiny locked folder should fold into Other");
        assert_eq!(
            other_block.unreadable, 3,
            "folded unreadable count must be preserved on Other"
        );
    }

    #[test]
    fn rolled_up_unreadable_counts_propagate_to_top_level_other() {
        let mut windows = dir("Windows", 80_000, 100, vec![]);
        windows.unreadable = 2;
        let users = dir("Users", 120_000, 200, vec![]);

        // 20_000 bytes and 3 unreadable folders were rolled up into C:'s other_bytes.
        let mut tree = dir("C:", 220_000, 300, vec![users, windows]);
        tree.unreadable = 5;

        let res = layout(&tree, &[], 800.0, 220.0);
        assert_non_overlapping_within_bounds(&res);

        let win_block = res.blocks.iter().find(|b| b.name == "Windows").unwrap();
        assert_eq!(win_block.unreadable, 2);

        let other_block = res
            .blocks
            .iter()
            .find(|b| matches!(b.kind, BlockKind::Other { .. }))
            .expect("rolled-up bytes should produce a top-level Other block");
        assert_eq!(other_block.bytes, 20_000);
        assert_eq!(
            other_block.unreadable, 3,
            "rolled-up unreadable count must be preserved on Other"
        );
    }

    #[test]
    fn skipped_zero_byte_unreadable_children_propagate_without_double_counting() {
        let mut denied_zero = dir("System Volume Information", 0, 0, vec![]);
        denied_zero.unreadable = 3;
        let mut tiny_folded = dir("Recovery", 500, 1, vec![]);
        tiny_folded.unreadable = 1;
        let mut windows = dir("Windows", 80_000, 100, vec![]);
        windows.unreadable = 2;
        let users = dir("Users", 100_000, 200, vec![]);

        // 19_500 bytes and 4 unreadable folders rolled up into parent, plus
        // denied_zero (3), tiny_folded (1), and windows (2) => total 10.
        let mut tree = dir(
            "C:",
            200_000,
            301,
            vec![users, windows, tiny_folded, denied_zero.clone()],
        );
        tree.unreadable = 10;

        let res = layout(&tree, &[], 800.0, 220.0);
        assert_non_overlapping_within_bounds(&res);

        let win_block = res.blocks.iter().find(|b| b.name == "Windows").unwrap();
        assert_eq!(win_block.unreadable, 2);

        let other_block = res
            .blocks
            .iter()
            .find(|b| matches!(b.kind, BlockKind::Other { .. }))
            .expect("expected top-level Other block");
        assert_eq!(
            other_block.unreadable, 8,
            "Other must carry rolled-up (4) + skipped zero-byte (3) + folded (1) without double counting"
        );
        let total_unreadable: u32 = res.blocks.iter().map(|b| b.unreadable).sum();
        assert_eq!(total_unreadable, 10);

        // Synthetic tree where parent.unreadable was not summed over the zero-byte child.
        let mut synthetic = dir(
            "C:",
            200_000,
            200,
            vec![dir("Users", 180_000, 200, vec![]), denied_zero],
        );
        synthetic.unreadable = 0;

        let res_syn = layout(&synthetic, &[], 800.0, 220.0);
        assert_non_overlapping_within_bounds(&res_syn);
        let syn_other = res_syn
            .blocks
            .iter()
            .find(|b| matches!(b.kind, BlockKind::Other { .. }))
            .expect("expected Other block for synthetic tree");
        assert_eq!(
            syn_other.unreadable, 3,
            "skipped zero-byte child unreadable count must still propagate when parent.unreadable is 0"
        );
    }

    #[test]
    fn subdivided_folder_propagates_unreadable_counts_to_its_other_tile() {
        let mut denied_zero = dir("Locked", 0, 0, vec![]);
        denied_zero.unreadable = 2;
        let mut alice = dir("Alice", 90_000, 100, vec![]);
        alice.unreadable = 1;
        let bob = dir("Bob", 60_000, 50, vec![]);

        // Users has 30_000 rolled-up bytes with 4 rolled-up unreadable folders,
        // plus Alice (1) and zero-byte Locked (2) => total 7.
        let mut users = dir("Users", 180_000, 150, vec![alice, bob, denied_zero]);
        users.unreadable = 7;

        let windows = dir("Windows", 60_000, 80, vec![]);
        let mut tree = dir("C:", 240_000, 230, vec![users, windows]);
        tree.unreadable = 7;

        let res = layout(&tree, &[], 830.0, 220.0);
        assert_non_overlapping_within_bounds(&res);

        let alice_block = res
            .blocks
            .iter()
            .find(|b| b.display_path == "Users / Alice")
            .expect("Users should subdivide into Alice");
        assert_eq!(alice_block.unreadable, 1);

        let users_other = res
            .blocks
            .iter()
            .find(|b| b.display_path == "Other in Users")
            .expect("subdivided Users should have an Other in Users block");
        assert_eq!(users_other.bytes, 30_000);
        assert_eq!(
            users_other.unreadable, 6,
            "Other in Users must carry rolled-up (4) + skipped zero-byte (2) without double counting"
        );
        let total_unreadable: u32 = res.blocks.iter().map(|b| b.unreadable).sum();
        assert_eq!(total_unreadable, 7);
    }

    #[test]
    fn subdivision_falls_back_when_no_other_tile_can_carry_unreadable_count() {
        let mut denied_zero = dir("Locked", 0, 0, vec![]);
        denied_zero.unreadable = 2;
        let alice = dir("Alice", 120_000, 100, vec![]);
        let bob = dir("Bob", 60_000, 50, vec![]);

        // All 180_000 bytes belong to Alice + Bob (other_bytes == 0), so subdividing
        // Users would emit no Other block and would lose the 2 unreadable folders.
        let mut users = dir("Users", 180_000, 150, vec![alice, bob, denied_zero]);
        users.unreadable = 2;

        let windows = dir("Windows", 60_000, 80, vec![]);
        let mut tree = dir("C:", 240_000, 230, vec![users, windows]);
        tree.unreadable = 2;

        let res = layout(&tree, &[], 830.0, 220.0);
        assert_non_overlapping_within_bounds(&res);

        let users_block = res
            .blocks
            .iter()
            .find(|b| b.display_path == "Users")
            .expect("Users must stay whole rather than drop its unreadable count");
        assert_eq!(users_block.depth, 0);
        assert_eq!(users_block.unreadable, 2);
        assert!(
            !res.blocks
                .iter()
                .any(|b| b.display_path.starts_with("Users / ")),
            "Users must not subdivide when no Other tile can carry its unreadable count"
        );
    }

    #[test]
    fn deep_tree_subdivides_large_folders_and_bounds_depth() {
        // Build a 10-level deep tree under Users/Alice alongside a sibling Bob.
        let mut deep = dir("Leaf", 60_000, 10, vec![]);
        for level in (0..8).rev() {
            deep = dir(&format!("L{level}"), 60_000, 10, vec![deep]);
        }
        let alice = dir(
            "Alice",
            120_000,
            100,
            vec![deep, dir("Downloads", 60_000, 50, vec![])],
        );
        let bob = dir("Bob", 60_000, 40, vec![]);
        let users = dir("Users", 180_000, 140, vec![alice, bob]);
        let windows = dir("Windows", 60_000, 80, vec![]);
        let tree = dir("C:", 240_000, 220, vec![users, windows]);

        let res = layout(&tree, &[], 830.0, 220.0);
        assert_non_overlapping_within_bounds(&res);

        // Users is large enough to subdivide into Alice / Bob (and Alice into L0 / Downloads).
        assert!(
            res.blocks.iter().any(|b| b.depth >= 1),
            "large folder with major children should subdivide"
        );
        assert!(
            res.blocks.iter().all(|b| b.depth <= MAX_SUBDIVIDE_DEPTH),
            "depth must never exceed MAX_SUBDIVIDE_DEPTH"
        );
        for b in &res.blocks {
            if matches!(b.kind, BlockKind::Folder { .. }) {
                assert!(
                    b.rect.width() >= MIN_TARGET && b.rect.height() >= MIN_TARGET,
                    "subdivided clickable folder {:?} fell below MIN_TARGET: {:?}",
                    b.display_path,
                    b.rect
                );
            }
        }
    }

    #[test]
    fn layout_is_deterministic_across_repeated_calls() {
        let tree = dir(
            "C:",
            100_000,
            300,
            vec![
                dir("Alpha", 25_000, 50, vec![]),
                dir("Beta", 25_000, 50, vec![]),
                dir("Gamma", 25_000, 50, vec![]),
                dir("Delta", 25_000, 50, vec![]),
            ],
        );
        let a = layout(&tree, &[], 800.0, 220.0);
        let b = layout(&tree, &[], 800.0, 220.0);
        assert_eq!(a, b);
    }
}
