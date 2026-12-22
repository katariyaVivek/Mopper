//! Pure read-only clipboard formatters for scanned drives, inspected folders,
//! and cleanup receipts. Writes nothing to disk.

use crate::clean::Receipt;
use crate::model::{fmt_bytes, fmt_count, DirNode, Drive};
use std::fmt::Write;
use std::path::Path;

/// Minimum size (1 MiB) for direct root files included in drive overview
/// exports, matching Mopper's 1 MB drive-tree folding threshold.
pub const MIN_DRIVE_ROOT_FILE_BYTES: u64 = 1 << 20;

/// Borrowed view of a scanned drive for clipboard export.
pub struct DriveExport<'a> {
    pub letter: &'a str,
    pub info: &'a Drive,
    pub tree: &'a DirNode,
    pub root_files: &'a [(String, u64)],
    pub status_label: &'a str,
}

/// Borrowed content of an inspected folder or file for clipboard export.
pub enum InspectedContent<'a> {
    Folder {
        node: &'a DirNode,
        big_files: &'a [(String, u64)],
    },
    File {
        size: u64,
    },
}

/// Borrowed view of the active *Inspected folder* card for clipboard export.
pub struct InspectedExport<'a> {
    pub path: &'a Path,
    pub verdict: &'a str,
    pub consequence: &'a str,
    pub content: InspectedContent<'a>,
}

/// Borrowed view of a completed cleanup receipt for clipboard export.
pub struct ReceiptExport<'a> {
    pub title: &'a str,
    pub letter: &'a str,
    pub receipt: &'a Receipt,
}

/// Format a byte count with an ASCII `>= ` lower-bound prefix when any
/// subfolder could not be read.
pub fn fmt_size_bound(bytes: u64, unreadable: u32) -> String {
    if unreadable > 0 {
        format!(">= {}", fmt_bytes(bytes))
    } else {
        fmt_bytes(bytes)
    }
}

/// Neutralize spreadsheet formula-injection prefixes (`=`, `+`, `-`, `@`,
/// tab, carriage return) in user-controlled text cells (paths, names, labels)
/// before RFC 4180 quoting.
pub fn csv_escape_text(raw: &str) -> String {
    let needs_guard = raw
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r'));
    if needs_guard {
        let mut guarded = String::with_capacity(raw.len() + 1);
        guarded.push('\'');
        guarded.push_str(raw);
        csv_escape(&guarded)
    } else {
        csv_escape(raw)
    }
}

/// RFC 4180 quoting for a single CSV cell.
pub fn csv_escape(raw: &str) -> String {
    if raw.contains([',', '"', '\n', '\r']) {
        let mut out = String::with_capacity(raw.len() + 2);
        out.push('"');
        for ch in raw.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
        out
    } else {
        raw.to_string()
    }
}

/// Join a display path with a child segment without mixing `/` into Windows
/// paths when running tests on Linux.
fn join_display_path(parent: &str, child: &str) -> String {
    if parent.is_empty() {
        return child.to_string();
    }
    let sep = if parent.contains('\\') || (parent.len() == 2 && parent.ends_with(':')) {
        '\\'
    } else {
        '/'
    };
    if parent.ends_with('\\') || parent.ends_with('/') {
        format!("{parent}{child}")
    } else {
        format!("{parent}{sep}{child}")
    }
}

fn plural_word(n: u64, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", fmt_count(n))
    }
}

fn write_dir_tree_summary(out: &mut String, node: &DirNode, depth: usize) {
    let indent = "  ".repeat(depth);
    let size = fmt_size_bound(node.bytes, node.unreadable);
    if node.unreadable > 0 {
        let _ = writeln!(
            out,
            "{indent}{}  {}  ({} unreadable)",
            node.name,
            size,
            plural_word(u64::from(node.unreadable), "folder", "folders"),
        );
    } else {
        let _ = writeln!(out, "{indent}{}  {}", node.name, size);
    }
    for child in &node.children {
        write_dir_tree_summary(out, child, depth + 1);
    }
}

fn write_dir_tree_csv(out: &mut String, parent_path: &str, node: &DirNode) {
    let full_path = join_display_path(parent_path, &node.name);
    let lower = node.unreadable > 0;
    let _ = writeln!(
        out,
        "{},{},folder,{},{},{},{},{}",
        csv_escape_text(&full_path),
        csv_escape_text(&node.name),
        node.bytes,
        csv_escape(&fmt_size_bound(node.bytes, node.unreadable)),
        lower,
        node.files,
        node.unreadable,
    );
    for child in &node.children {
        write_dir_tree_csv(out, &full_path, child);
    }
}

/// Format an in-memory scanned drive overview as a plain-text summary.
pub fn drive_summary(drive: &DriveExport<'_>) -> String {
    let mut out = String::new();
    let root_display = drive.info.root.display().to_string();
    if drive.info.label.is_empty() {
        let _ = writeln!(out, "Drive {} ({root_display})", drive.letter);
    } else {
        let _ = writeln!(
            out,
            "Drive {} ({root_display}) - {}",
            drive.letter, drive.info.label
        );
    }
    let used = drive.info.total.saturating_sub(drive.info.free);
    let _ = writeln!(
        out,
        "Status: {} | Total: {} | Used: {} | Free: {}",
        drive.status_label,
        fmt_bytes(drive.info.total),
        fmt_bytes(used),
        fmt_bytes(drive.info.free),
    );
    let scanned_size = fmt_size_bound(drive.tree.bytes, drive.tree.unreadable);
    if drive.tree.unreadable > 0 {
        let _ = writeln!(
            out,
            "Scanned: {} in {} ({} unreadable)",
            scanned_size,
            plural_word(drive.tree.files, "file", "files"),
            plural_word(u64::from(drive.tree.unreadable), "folder", "folders"),
        );
    } else {
        let _ = writeln!(
            out,
            "Scanned: {} in {}",
            scanned_size,
            plural_word(drive.tree.files, "file", "files"),
        );
    }

    if !drive.tree.children.is_empty() {
        let _ = writeln!(out, "\nFolders (1 MB or larger):");
        for child in &drive.tree.children {
            write_dir_tree_summary(&mut out, child, 1);
        }
    }

    let large_root: Vec<&(String, u64)> = drive
        .root_files
        .iter()
        .filter(|(_, bytes)| *bytes >= MIN_DRIVE_ROOT_FILE_BYTES)
        .collect();
    if !large_root.is_empty() {
        let _ = writeln!(out, "\nLarge root files:");
        for (name, bytes) in large_root {
            let _ = writeln!(out, "  {name}  {}", fmt_bytes(*bytes));
        }
    }

    out
}

/// Format an in-memory scanned drive tree and large root files as RFC 4180 CSV.
pub fn drive_csv(drive: &DriveExport<'_>) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "path,name,kind,size_bytes,size,lower_bound,files,unreadable_folders"
    );
    let root_display = drive.info.root.display().to_string();
    let root_name = if drive.letter.is_empty() {
        root_display.as_str()
    } else {
        drive.letter
    };
    let _ = writeln!(
        out,
        "{},{},drive,{},{},{},{},{}",
        csv_escape_text(&root_display),
        csv_escape_text(root_name),
        drive.tree.bytes,
        csv_escape(&fmt_size_bound(drive.tree.bytes, drive.tree.unreadable)),
        drive.tree.unreadable > 0,
        drive.tree.files,
        drive.tree.unreadable,
    );
    for child in &drive.tree.children {
        write_dir_tree_csv(&mut out, &root_display, child);
    }
    for (name, bytes) in drive
        .root_files
        .iter()
        .filter(|(_, bytes)| *bytes >= MIN_DRIVE_ROOT_FILE_BYTES)
    {
        let full_path = join_display_path(&root_display, name);
        let _ = writeln!(
            out,
            "{},{},file,{},{},false,1,0",
            csv_escape_text(&full_path),
            csv_escape_text(name),
            bytes,
            csv_escape(&fmt_bytes(*bytes)),
        );
    }
    out
}

/// Format an in-memory *Inspected folder* (or dropped file) as a plain-text summary.
pub fn inspected_summary(insp: &InspectedExport<'_>) -> String {
    let mut out = String::new();
    let path_display = insp.path.display().to_string();
    let _ = writeln!(out, "Inspected: {path_display}");
    if !insp.verdict.is_empty() {
        let _ = writeln!(out, "Verdict: {}", insp.verdict);
    }
    match insp.content {
        InspectedContent::File { size } => {
            let _ = writeln!(out, "Size: {}", fmt_bytes(size));
            if !insp.consequence.is_empty() {
                let _ = writeln!(out, "Note: {}", insp.consequence);
            }
        }
        InspectedContent::Folder { node, big_files } => {
            let _ = writeln!(out, "Size: {}", fmt_size_bound(node.bytes, node.unreadable));
            let _ = writeln!(out, "Files: {}", plural_word(node.files, "file", "files"));
            if node.unreadable > 0 {
                let _ = writeln!(
                    out,
                    "Unreadable folders: {} (size is a lower bound)",
                    fmt_count(u64::from(node.unreadable))
                );
            }
            if !insp.consequence.is_empty() {
                let _ = writeln!(out, "Note: {}", insp.consequence);
            }
            if !node.children.is_empty() {
                let _ = writeln!(out, "\nChild folders:");
                for child in &node.children {
                    let size = fmt_size_bound(child.bytes, child.unreadable);
                    if child.unreadable > 0 {
                        let _ = writeln!(
                            out,
                            "  {}  {}  ({} unreadable)",
                            child.name,
                            size,
                            plural_word(u64::from(child.unreadable), "folder", "folders"),
                        );
                    } else {
                        let _ = writeln!(out, "  {}  {}", child.name, size);
                    }
                }
            }
            if !big_files.is_empty() {
                let _ = writeln!(out, "\nTop direct files:");
                for (name, bytes) in big_files {
                    let _ = writeln!(out, "  {name}  {}", fmt_bytes(*bytes));
                }
            }
            let big_sum: u64 = big_files.iter().map(|(_, b)| *b).sum();
            let rest_other = node.other_bytes.saturating_sub(big_sum);
            if rest_other > 0 {
                let _ = writeln!(out, "\nFiles and small folders: {}", fmt_bytes(rest_other));
            }
        }
    }
    out
}

/// Format an in-memory *Inspected folder* (or dropped file) as RFC 4180 CSV.
pub fn inspected_csv(insp: &InspectedExport<'_>) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "path,name,kind,size_bytes,size,lower_bound,files,unreadable_folders,verdict"
    );
    let path_display = insp.path.display().to_string();
    let root_name = path_display
        .trim_end_matches(['\\', '/'])
        .rsplit(['\\', '/'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(&path_display)
        .to_string();

    match insp.content {
        InspectedContent::File { size } => {
            let _ = writeln!(
                out,
                "{},{},file,{},{},false,1,0,{}",
                csv_escape_text(&path_display),
                csv_escape_text(&root_name),
                size,
                csv_escape(&fmt_bytes(size)),
                csv_escape_text(insp.verdict),
            );
        }
        InspectedContent::Folder { node, big_files } => {
            let _ = writeln!(
                out,
                "{},{},folder,{},{},{},{},{},{}",
                csv_escape_text(&path_display),
                csv_escape_text(&root_name),
                node.bytes,
                csv_escape(&fmt_size_bound(node.bytes, node.unreadable)),
                node.unreadable > 0,
                node.files,
                node.unreadable,
                csv_escape_text(insp.verdict),
            );
            for child in &node.children {
                let child_path = join_display_path(&path_display, &child.name);
                let _ = writeln!(
                    out,
                    "{},{},folder,{},{},{},{},{},",
                    csv_escape_text(&child_path),
                    csv_escape_text(&child.name),
                    child.bytes,
                    csv_escape(&fmt_size_bound(child.bytes, child.unreadable)),
                    child.unreadable > 0,
                    child.files,
                    child.unreadable,
                );
            }
            for (name, bytes) in big_files {
                let file_path = join_display_path(&path_display, name);
                let _ = writeln!(
                    out,
                    "{},{},file,{},{},false,1,0,",
                    csv_escape_text(&file_path),
                    csv_escape_text(name),
                    bytes,
                    csv_escape(&fmt_bytes(*bytes)),
                );
            }
            let big_sum: u64 = big_files.iter().map(|(_, b)| *b).sum();
            let rest_other = node.other_bytes.saturating_sub(big_sum);
            if rest_other > 0 {
                let _ = writeln!(
                    out,
                    "{},{},other,{},{},false,0,0,",
                    csv_escape_text(&path_display),
                    csv_escape_text("Files and small folders"),
                    rest_other,
                    csv_escape(&fmt_bytes(rest_other)),
                );
            }
        }
    }
    out
}

/// Plain-English notes explaining a cleanup `Receipt`. Shared between the
/// *What happened* UI (`app.rs`) and *Copy receipt* (`receipt_summary`).
/// When `max_problems` is `Some(n)`, truncates `r.problems` after `n` lines
/// with an "…and M more like these." trailer.
pub fn receipt_notes(r: &Receipt, max_problems: Option<usize>) -> Vec<String> {
    let mut notes = Vec::new();
    if !r.recycled.is_empty() {
        notes.push(
            "Recycled files still take up space until the Recycle Bin is emptied. Until then you can restore them from there."
                .into(),
        );
    }
    if !r.in_use.is_empty() {
        notes.push(
            "Another program had some of these open, so they were left. They usually free up after a restart; then scan and clean again."
                .into(),
        );
    }
    if !r.denied.is_empty() {
        notes.push(
            "Windows refused some of these. They may still be in use, protected by permissions, or already being deleted; Mopper can't tell which and doesn't change permissions."
                .into(),
        );
    }
    if !r.changed.is_empty() {
        notes.push(
            "Some files were new, bigger, or no longer plain files when Mopper checked them, so they were left: Mopper never cleans more than it showed you. Scan again to include them."
                .into(),
        );
    }
    if !r.no_bin.is_empty() {
        notes.push(
            "Windows can't put some of these in the Recycle Bin: they're bigger than the Bin allows, or the Bin is turned off for this drive. Mopper left them rather than delete them for good."
                .into(),
        );
    }
    if r.free_gained()
        .is_some_and(|g| (g - r.deleted.bytes as i64).unsigned_abs() > 64 * 1024 * 1024)
    {
        notes.push(
            "Free space changed by a different amount than Mopper deleted, usually because other programs were writing to the drive at the same time."
                .into(),
        );
    }
    match max_problems {
        Some(limit) => {
            notes.extend(
                r.problems
                    .iter()
                    .take(limit)
                    .map(crate::errors::UserError::message),
            );
            if r.problems.len() > limit {
                notes.push(format!(
                    "…and {} more like these.",
                    r.problems.len() - limit
                ));
            }
        }
        None => notes.extend(r.problems.iter().map(crate::errors::UserError::message)),
    }
    notes
}

/// Format a completed cleanup `Receipt` as a plain-text record for the clipboard.
pub fn receipt_summary(exp: &ReceiptExport<'_>) -> String {
    let r = exp.receipt;
    let mut out = String::new();
    let heading = if r.stopped {
        "Cleaning stopped partway"
    } else {
        "What happened"
    };
    if exp.title.is_empty() {
        let _ = writeln!(out, "{heading}");
    } else {
        let _ = writeln!(out, "{} - {heading}", exp.title);
    }
    if !r.deleted.is_empty() || r.recycled.is_empty() {
        let _ = writeln!(
            out,
            "Deleted ({}): {}",
            plural_word(r.deleted.files, "file", "files"),
            fmt_bytes(r.deleted.bytes)
        );
    }
    if !r.recycled.is_empty() {
        let _ = writeln!(
            out,
            "Recycled ({}): {}",
            plural_word(r.recycled.files, "file", "files"),
            fmt_bytes(r.recycled.bytes)
        );
    }
    if !r.kept.is_empty() {
        let _ = writeln!(out, "Kept: {}", fmt_bytes(r.kept.bytes));
    }
    if !r.stopped {
        let _ = writeln!(
            out,
            "Left, in use ({}): {}",
            fmt_count(r.in_use.count),
            fmt_bytes(r.in_use.bytes)
        );
        for (label, t) in [
            ("Left, Windows refused", &r.denied),
            ("Left, changed since the scan", &r.changed),
            ("Left, the Bin can't take it", &r.no_bin),
        ] {
            if !t.is_empty() {
                let _ = writeln!(
                    out,
                    "{label} ({}): {}",
                    fmt_count(t.count),
                    fmt_bytes(t.bytes)
                );
            }
        }
    }
    let _ = writeln!(out, "The scan measured: {}", fmt_bytes(r.measured));
    if let Some(g) = r.free_gained() {
        let delta = if g >= 0 {
            format!("+{}", fmt_bytes(g as u64))
        } else {
            format!("-{}", fmt_bytes(g.unsigned_abs()))
        };
        if exp.letter.is_empty() {
            let _ = writeln!(out, "Free space: {delta}");
        } else {
            let _ = writeln!(out, "{} free space: {delta}", exp.letter);
        }
    }
    let notes = receipt_notes(r, None);
    if !notes.is_empty() {
        let _ = writeln!(out, "\nNotes:");
        for note in notes {
            let _ = writeln!(out, "- {note}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DriveKind;
    use std::path::PathBuf;

    fn sample_drive() -> (Drive, DirNode, Vec<(String, u64)>) {
        let info = Drive {
            root: PathBuf::from(r"C:\"),
            label: "Windows".into(),
            kind: DriveKind::Internal,
            total: 500 << 30,
            free: 142 << 30,
            recycle_bin: 10 << 20,
            bus: None,
            hotplug: None,
        };
        let tree = DirNode {
            name: r"C:\".into(),
            bytes: 226 << 30,
            files: 938_255,
            newest: 0,
            children: vec![
                DirNode {
                    name: "Users".into(),
                    bytes: 184 << 30,
                    files: 700_000,
                    newest: 0,
                    children: vec![DirNode {
                        name: "alex".into(),
                        bytes: 180 << 30,
                        files: 680_000,
                        newest: 0,
                        children: vec![],
                        other_bytes: 0,
                        denied: false,
                        unreadable: 0,
                    }],
                    other_bytes: 4 << 30,
                    denied: false,
                    unreadable: 0,
                },
                DirNode {
                    name: "Windows".into(),
                    bytes: 42 << 30,
                    files: 238_255,
                    newest: 0,
                    children: vec![],
                    other_bytes: 0,
                    denied: false,
                    unreadable: 3,
                },
            ],
            other_bytes: 0,
            denied: false,
            unreadable: 3,
        };
        let root_files = vec![
            ("hiberfil.sys".into(), 12 << 30),
            ("pagefile.sys".into(), 4 << 30),
            ("tiny.ini".into(), 256),
        ];
        (info, tree, root_files)
    }

    #[test]
    fn rfc4180_escaping_quotes_commas_quotes_and_newlines() {
        assert_eq!(csv_escape("plain"), "plain");
        assert_eq!(csv_escape("a,b"), "\"a,b\"");
        assert_eq!(csv_escape("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_escape("line1\nline2"), "\"line1\nline2\"");
        assert_eq!(csv_escape("cr\rhere"), "\"cr\rhere\"");
    }

    #[test]
    fn formula_injection_prefixes_are_neutralized_before_quoting() {
        for prefix in ['=', '+', '-', '@', '\t', '\r'] {
            let raw = format!("{prefix}CMD|'/C calc'!A0");
            let escaped = csv_escape_text(&raw);
            let unquoted = escaped
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(&escaped);
            assert!(
                unquoted.starts_with('\''),
                "prefix {prefix:?} must be neutralized with leading quote: got {escaped:?}"
            );
        }
        // Combined formula prefix + comma/quote still produces valid RFC 4180 CSV.
        assert_eq!(
            csv_escape_text("=SUM(A1,B1),\"x\""),
            "\"'=SUM(A1,B1),\"\"x\"\"\""
        );
        // Safe prefixes are untouched.
        assert_eq!(csv_escape_text(r"C:\Users\alex"), r"C:\Users\alex");
    }

    #[test]
    fn drive_summary_and_csv_include_metadata_nested_children_root_files_and_lower_bound() {
        let (info, tree, root_files) = sample_drive();
        let exp = DriveExport {
            letter: "C:",
            info: &info,
            tree: &tree,
            root_files: &root_files,
            status_label: "Complete",
        };

        let summary = drive_summary(&exp);
        assert!(summary.contains("Drive C: (C:\\) - Windows"), "{summary}");
        assert!(summary.contains("Total: 500 GB"), "{summary}");
        assert!(summary.contains("Free: 142 GB"), "{summary}");
        assert!(
            summary.contains("Scanned: >= 226 GB in 938,255 files (3 folders unreadable)"),
            "{summary}"
        );
        assert!(summary.contains("  Users  184 GB\n"), "{summary}");
        assert!(summary.contains("    alex  180 GB\n"), "{summary}");
        assert!(
            summary.contains("  Windows  >= 42.0 GB  (3 folders unreadable)\n"),
            "{summary}"
        );
        assert!(summary.contains("  hiberfil.sys  12.0 GB\n"), "{summary}");
        assert!(summary.contains("  pagefile.sys  4.00 GB\n"), "{summary}");
        assert!(
            !summary.contains("tiny.ini"),
            "root files below 1 MB must be excluded: {summary}"
        );

        let csv = drive_csv(&exp);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(
            lines[0],
            "path,name,kind,size_bytes,size,lower_bound,files,unreadable_folders"
        );
        assert!(
            lines[1].starts_with("C:\\,C:,drive,") && lines[1].contains(">= 226 GB,true,938255,3"),
            "{}",
            lines[1]
        );
        assert!(csv.contains("C:\\Users,Users,folder,"), "{csv}");
        assert!(csv.contains("C:\\Users\\alex,alex,folder,"), "{csv}");
        assert!(
            csv.contains("C:\\Windows,Windows,folder,") && csv.contains(">= 42.0 GB,true,238255,3"),
            "{csv}"
        );
        assert!(csv.contains("C:\\hiberfil.sys,hiberfil.sys,file,"), "{csv}");
        assert!(!csv.contains("tiny.ini"), "{csv}");
    }

    #[test]
    fn inspected_summary_and_csv_include_verdict_children_files_other_bytes_and_lower_bound() {
        let node = DirNode {
            name: "Local".into(),
            bytes: 50 << 30,
            files: 12_345,
            newest: 0,
            children: vec![
                DirNode {
                    name: "=Evil,Folder".into(),
                    bytes: 14 << 30,
                    files: 1_000,
                    newest: 0,
                    children: vec![],
                    other_bytes: 0,
                    denied: false,
                    unreadable: 2,
                },
                DirNode {
                    name: "Packages".into(),
                    bytes: 12 << 30,
                    files: 5_000,
                    newest: 0,
                    children: vec![],
                    other_bytes: 0,
                    denied: false,
                    unreadable: 0,
                },
            ],
            other_bytes: 6 << 30,
            denied: false,
            unreadable: 2,
        };
        let big_files = vec![("dump.bin".into(), 2 << 30)];
        let path = PathBuf::from(r"C:\Users\alex\AppData\Local");
        let exp = InspectedExport {
            path: &path,
            verdict: "App data",
            consequence: "Per-user application caches and state.",
            content: InspectedContent::Folder {
                node: &node,
                big_files: &big_files,
            },
        };

        let summary = inspected_summary(&exp);
        assert!(
            summary.contains(r"Inspected: C:\Users\alex\AppData\Local"),
            "{summary}"
        );
        assert!(summary.contains("Verdict: App data"), "{summary}");
        assert!(summary.contains("Size: >= 50.0 GB"), "{summary}");
        assert!(
            summary.contains("Unreadable folders: 2 (size is a lower bound)"),
            "{summary}"
        );
        assert!(
            summary.contains("  =Evil,Folder  >= 14.0 GB  (2 folders unreadable)"),
            "{summary}"
        );
        assert!(summary.contains("  dump.bin  2.00 GB"), "{summary}");
        assert!(
            summary.contains("Files and small folders: 4.00 GB"),
            "{summary}"
        );

        let csv = inspected_csv(&exp);
        assert!(
            csv.starts_with(
                "path,name,kind,size_bytes,size,lower_bound,files,unreadable_folders,verdict\n"
            ),
            "{csv}"
        );
        assert!(
            csv.contains(r"C:\Users\alex\AppData\Local,Local,folder,")
                && csv.contains(">= 50.0 GB,true,12345,2,App data"),
            "{csv}"
        );
        assert!(
            csv.contains("\"'=Evil,Folder\",folder,"),
            "child folder name with leading '=' and ',' must be neutralized and quoted: {csv}"
        );
        assert!(
            csv.contains(r"C:\Users\alex\AppData\Local\dump.bin,dump.bin,file,"),
            "{csv}"
        );
        assert!(
            csv.contains("Files and small folders,other,4294967296,4.00 GB,false,0,0,"),
            "{csv}"
        );
    }

    #[test]
    fn receipt_summary_formats_counts_skipped_reasons_delta_and_notes() {
        let mut r = Receipt {
            measured: 600 << 20,
            free_before: Some(100 << 30),
            free_after: Some((100 << 30) + (440 << 20)),
            ..Default::default()
        };
        r.deleted.add_many("thumb.db".into(), 450 << 20, 1200);
        r.recycled.add_many("old".into(), 100 << 20, 40);
        r.kept.add_many("saves".into(), 20 << 20, 5);
        r.in_use.add("locked.dat".into(), 10 << 20);
        r.denied.add("perm.dat".into(), 5 << 20);
        r.changed.add("grew.dat".into(), 8 << 20);
        r.no_bin.add("huge.bin".into(), 7 << 20);
        r.problems
            .push(crate::errors::UserError::plain("Couldn't list subfolder."));

        let text = receipt_summary(&ReceiptExport {
            title: "Thumbnails",
            letter: "C:",
            receipt: &r,
        });
        assert!(text.contains("Thumbnails - What happened"), "{text}");
        assert!(text.contains("Deleted (1,200 files): 450 MB"), "{text}");
        assert!(text.contains("Recycled (40 files): 100 MB"), "{text}");
        assert!(text.contains("Kept: 20.0 MB"), "{text}");
        assert!(text.contains("Left, in use (1): 10.0 MB"), "{text}");
        assert!(
            text.contains("Left, Windows refused (1): 5.00 MB"),
            "{text}"
        );
        assert!(
            text.contains("Left, changed since the scan (1): 8.00 MB"),
            "{text}"
        );
        assert!(
            text.contains("Left, the Bin can't take it (1): 7.00 MB"),
            "{text}"
        );
        assert!(text.contains("The scan measured: 600 MB"), "{text}");
        assert!(text.contains("C: free space: +440 MB"), "{text}");
        assert!(
            text.contains("Recycled files still take up space until the Recycle Bin is emptied."),
            "{text}"
        );
        assert!(
            text.contains("Another program had some of these open"),
            "{text}"
        );
        assert!(text.contains("Windows refused some of these."), "{text}");
        assert!(
            text.contains("Some files were new, bigger, or no longer plain files"),
            "{text}"
        );
        assert!(
            text.contains("Windows can't put some of these in the Recycle Bin"),
            "{text}"
        );
        assert!(text.contains("- Couldn't list subfolder."), "{text}");
    }

    #[test]
    fn receipt_summary_handles_stopped_partway_and_negative_delta() {
        let mut r = Receipt {
            measured: 200 << 20,
            free_before: Some(50 << 30),
            free_after: Some((50 << 30) - (10 << 20)),
            stopped: true,
            ..Default::default()
        };
        r.deleted.add_many("a.tmp".into(), 50 << 20, 3);

        let text = receipt_summary(&ReceiptExport {
            title: "Temp files",
            letter: "C:",
            receipt: &r,
        });
        assert!(
            text.contains("Temp files - Cleaning stopped partway"),
            "{text}"
        );
        assert!(text.contains("Deleted (3 files): 50.0 MB"), "{text}");
        assert!(!text.contains("Left, in use"), "{text}");
        assert!(text.contains("C: free space: -10.0 MB"), "{text}");
    }
}
