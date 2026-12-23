//! Pure read-only clipboard formatters for scanned drives, inspected folders,
//! and cleanup receipts. Writes nothing to disk.

use crate::clean::Receipt;
use crate::model::{write_bytes, write_count, DirNode, Drive};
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

fn write_size_bound(out: &mut String, bytes: u64, unreadable: u32) {
    if unreadable > 0 {
        out.push_str(">= ");
    }
    write_bytes(out, bytes);
}

/// Format a byte count with an ASCII `>= ` lower-bound prefix when any
/// subfolder could not be read.
#[cfg(test)]
pub fn fmt_size_bound(bytes: u64, unreadable: u32) -> String {
    let mut out = String::with_capacity(16);
    write_size_bound(&mut out, bytes, unreadable);
    out
}

fn write_csv_escape_text(out: &mut String, raw: &str) {
    let needs_guard = raw
        .as_bytes()
        .first()
        .is_some_and(|b| matches!(b, b'=' | b'+' | b'-' | b'@' | b'\t' | b'\r'));
    if !needs_guard {
        write_csv_escape(out, raw);
        return;
    }
    if raw.contains([',', '"', '\n', '\r']) {
        out.push('"');
        out.push('\'');
        for ch in raw.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
    } else {
        out.push('\'');
        out.push_str(raw);
    }
}

/// Neutralize spreadsheet formula-injection prefixes (`=`, `+`, `-`, `@`,
/// tab, carriage return) in user-controlled text cells (paths, names, labels)
/// before RFC 4180 quoting.
#[cfg(test)]
pub fn csv_escape_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    write_csv_escape_text(&mut out, raw);
    out
}

fn write_csv_escape(out: &mut String, raw: &str) {
    if raw.contains([',', '"', '\n', '\r']) {
        out.push('"');
        for ch in raw.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
    } else {
        out.push_str(raw);
    }
}

/// RFC 4180 quoting for a single CSV cell.
#[cfg(test)]
pub fn csv_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    write_csv_escape(&mut out, raw);
    out
}

/// Append a child segment to a display path buffer without mixing `/` into
/// Windows paths when running tests on Linux.
fn push_display_path(path_buf: &mut String, child: &str) {
    if !path_buf.is_empty() && !path_buf.ends_with('\\') && !path_buf.ends_with('/') {
        let sep = if path_buf.contains('\\') || (path_buf.len() == 2 && path_buf.ends_with(':')) {
            '\\'
        } else {
            '/'
        };
        path_buf.push(sep);
    }
    path_buf.push_str(child);
}

fn write_plural_word(out: &mut String, n: u64, one: &str, many: &str) {
    if n == 1 {
        out.push_str("1 ");
        out.push_str(one);
    } else {
        write_count(out, n);
        out.push(' ');
        out.push_str(many);
    }
}

fn write_indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn count_dir_nodes(nodes: &[DirNode]) -> usize {
    let mut total = 0usize;
    for node in nodes {
        total = total
            .saturating_add(1)
            .saturating_add(count_dir_nodes(&node.children));
    }
    total
}

fn write_dir_tree_summary(out: &mut String, node: &DirNode, depth: usize) {
    write_indent(out, depth);
    out.push_str(&node.name);
    out.push_str("  ");
    write_size_bound(out, node.bytes, node.unreadable);
    if node.unreadable > 0 {
        out.push_str("  (");
        write_plural_word(out, u64::from(node.unreadable), "folder", "folders");
        out.push_str(" unreadable)");
    }
    out.push('\n');
    for child in &node.children {
        write_dir_tree_summary(out, child, depth + 1);
    }
}

fn write_dir_tree_csv(out: &mut String, path_buf: &mut String, node: &DirNode) {
    let saved_len = path_buf.len();
    push_display_path(path_buf, &node.name);
    write_csv_escape_text(out, path_buf);
    out.push(',');
    write_csv_escape_text(out, &node.name);
    out.push_str(",folder,");
    let _ = write!(out, "{},", node.bytes);
    write_size_bound(out, node.bytes, node.unreadable);
    out.push(',');
    out.push_str(if node.unreadable > 0 { "true" } else { "false" });
    let _ = writeln!(out, ",{},{}", node.files, node.unreadable);
    for child in &node.children {
        write_dir_tree_csv(out, path_buf, child);
    }
    path_buf.truncate(saved_len);
}

/// Format an in-memory scanned drive overview as a plain-text summary.
pub fn drive_summary(drive: &DriveExport<'_>) -> String {
    let node_count = count_dir_nodes(&drive.tree.children);
    let large_root_count = drive
        .root_files
        .iter()
        .filter(|(_, bytes)| *bytes >= MIN_DRIVE_ROOT_FILE_BYTES)
        .count();
    let cap = 256usize
        .saturating_add(node_count.saturating_mul(48))
        .saturating_add(large_root_count.saturating_mul(40));
    let mut out = String::with_capacity(cap);
    if drive.info.label.is_empty() {
        let _ = writeln!(
            out,
            "Drive {} ({})",
            drive.letter,
            drive.info.root.display()
        );
    } else {
        let _ = writeln!(
            out,
            "Drive {} ({}) - {}",
            drive.letter,
            drive.info.root.display(),
            drive.info.label
        );
    }
    let used = drive.info.total.saturating_sub(drive.info.free);
    out.push_str("Status: ");
    out.push_str(drive.status_label);
    out.push_str(" | Total: ");
    write_bytes(&mut out, drive.info.total);
    out.push_str(" | Used: ");
    write_bytes(&mut out, used);
    out.push_str(" | Free: ");
    write_bytes(&mut out, drive.info.free);
    out.push('\n');

    out.push_str("Scanned: ");
    write_size_bound(&mut out, drive.tree.bytes, drive.tree.unreadable);
    out.push_str(" in ");
    write_plural_word(&mut out, drive.tree.files, "file", "files");
    if drive.tree.unreadable > 0 {
        out.push_str(" (");
        write_plural_word(
            &mut out,
            u64::from(drive.tree.unreadable),
            "folder",
            "folders",
        );
        out.push_str(" unreadable)");
    }
    out.push('\n');

    if !drive.tree.children.is_empty() {
        out.push_str("\nFolders (1 MB or larger):\n");
        for child in &drive.tree.children {
            write_dir_tree_summary(&mut out, child, 1);
        }
    }

    if large_root_count > 0 {
        out.push_str("\nLarge root files:\n");
        for (name, bytes) in drive
            .root_files
            .iter()
            .filter(|(_, bytes)| *bytes >= MIN_DRIVE_ROOT_FILE_BYTES)
        {
            out.push_str("  ");
            out.push_str(name);
            out.push_str("  ");
            write_bytes(&mut out, *bytes);
            out.push('\n');
        }
    }

    out
}

/// Format an in-memory scanned drive tree and large root files as RFC 4180 CSV.
pub fn drive_csv(drive: &DriveExport<'_>) -> String {
    let node_count = count_dir_nodes(&drive.tree.children);
    let large_root_count = drive
        .root_files
        .iter()
        .filter(|(_, bytes)| *bytes >= MIN_DRIVE_ROOT_FILE_BYTES)
        .count();
    let cap = 256usize
        .saturating_add(node_count.saturating_mul(144))
        .saturating_add(large_root_count.saturating_mul(96));
    let mut out = String::with_capacity(cap);
    out.push_str("path,name,kind,size_bytes,size,lower_bound,files,unreadable_folders\n");

    let mut path_buf =
        String::with_capacity(256usize.max(drive.info.root.as_os_str().len().saturating_add(64)));
    let _ = write!(path_buf, "{}", drive.info.root.display());
    let root_name = if drive.letter.is_empty() {
        path_buf.as_str()
    } else {
        drive.letter
    };
    write_csv_escape_text(&mut out, &path_buf);
    out.push(',');
    write_csv_escape_text(&mut out, root_name);
    out.push_str(",drive,");
    let _ = write!(out, "{},", drive.tree.bytes);
    write_size_bound(&mut out, drive.tree.bytes, drive.tree.unreadable);
    out.push(',');
    out.push_str(if drive.tree.unreadable > 0 {
        "true"
    } else {
        "false"
    });
    let _ = writeln!(out, ",{},{}", drive.tree.files, drive.tree.unreadable);

    for child in &drive.tree.children {
        write_dir_tree_csv(&mut out, &mut path_buf, child);
    }

    let base_len = path_buf.len();
    for (name, bytes) in drive
        .root_files
        .iter()
        .filter(|(_, bytes)| *bytes >= MIN_DRIVE_ROOT_FILE_BYTES)
    {
        push_display_path(&mut path_buf, name);
        write_csv_escape_text(&mut out, &path_buf);
        out.push(',');
        write_csv_escape_text(&mut out, name);
        out.push_str(",file,");
        let _ = write!(out, "{bytes},");
        write_bytes(&mut out, *bytes);
        out.push_str(",false,1,0\n");
        path_buf.truncate(base_len);
    }
    out
}

/// Format an in-memory *Inspected folder* (or dropped file) as a plain-text summary.
pub fn inspected_summary(insp: &InspectedExport<'_>) -> String {
    let cap = match insp.content {
        InspectedContent::File { .. } => 256,
        InspectedContent::Folder { node, big_files } => 256usize
            .saturating_add(node.children.len().saturating_mul(48))
            .saturating_add(big_files.len().saturating_mul(40)),
    };
    let mut out = String::with_capacity(cap);
    let _ = writeln!(out, "Inspected: {}", insp.path.display());
    if !insp.verdict.is_empty() {
        let _ = writeln!(out, "Verdict: {}", insp.verdict);
    }
    match insp.content {
        InspectedContent::File { size } => {
            out.push_str("Size: ");
            write_bytes(&mut out, size);
            out.push('\n');
            if !insp.consequence.is_empty() {
                let _ = writeln!(out, "Note: {}", insp.consequence);
            }
        }
        InspectedContent::Folder { node, big_files } => {
            out.push_str("Size: ");
            write_size_bound(&mut out, node.bytes, node.unreadable);
            out.push('\n');
            out.push_str("Files: ");
            write_plural_word(&mut out, node.files, "file", "files");
            out.push('\n');
            if node.unreadable > 0 {
                out.push_str("Unreadable folders: ");
                write_count(&mut out, u64::from(node.unreadable));
                out.push_str(" (size is a lower bound)\n");
            }
            if !insp.consequence.is_empty() {
                let _ = writeln!(out, "Note: {}", insp.consequence);
            }
            if !node.children.is_empty() {
                out.push_str("\nChild folders:\n");
                for child in &node.children {
                    out.push_str("  ");
                    out.push_str(&child.name);
                    out.push_str("  ");
                    write_size_bound(&mut out, child.bytes, child.unreadable);
                    if child.unreadable > 0 {
                        out.push_str("  (");
                        write_plural_word(
                            &mut out,
                            u64::from(child.unreadable),
                            "folder",
                            "folders",
                        );
                        out.push_str(" unreadable)");
                    }
                    out.push('\n');
                }
            }
            if !big_files.is_empty() {
                out.push_str("\nTop direct files:\n");
                for (name, bytes) in big_files {
                    out.push_str("  ");
                    out.push_str(name);
                    out.push_str("  ");
                    write_bytes(&mut out, *bytes);
                    out.push('\n');
                }
            }
            let big_sum: u64 = big_files.iter().map(|(_, b)| *b).sum();
            let rest_other = node.other_bytes.saturating_sub(big_sum);
            if rest_other > 0 {
                out.push_str("\nFiles and small folders: ");
                write_bytes(&mut out, rest_other);
                out.push('\n');
            }
        }
    }
    out
}

/// Format an in-memory *Inspected folder* (or dropped file) as RFC 4180 CSV.
pub fn inspected_csv(insp: &InspectedExport<'_>) -> String {
    let cap = match insp.content {
        InspectedContent::File { .. } => 256,
        InspectedContent::Folder { node, big_files } => 256usize
            .saturating_add(node.children.len().saturating_mul(144))
            .saturating_add(big_files.len().saturating_mul(96)),
    };
    let mut out = String::with_capacity(cap);
    out.push_str("path,name,kind,size_bytes,size,lower_bound,files,unreadable_folders,verdict\n");

    let mut path_buf =
        String::with_capacity(256usize.max(insp.path.as_os_str().len().saturating_add(64)));
    let _ = write!(path_buf, "{}", insp.path.display());

    match insp.content {
        InspectedContent::File { size } => {
            let root_name = path_buf
                .trim_end_matches(['\\', '/'])
                .rsplit(['\\', '/'])
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or(&path_buf);
            write_csv_escape_text(&mut out, &path_buf);
            out.push(',');
            write_csv_escape_text(&mut out, root_name);
            out.push_str(",file,");
            let _ = write!(out, "{size},");
            write_bytes(&mut out, size);
            out.push_str(",false,1,0,");
            write_csv_escape_text(&mut out, insp.verdict);
            out.push('\n');
        }
        InspectedContent::Folder { node, big_files } => {
            {
                let root_name = path_buf
                    .trim_end_matches(['\\', '/'])
                    .rsplit(['\\', '/'])
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&path_buf);
                write_csv_escape_text(&mut out, &path_buf);
                out.push(',');
                write_csv_escape_text(&mut out, root_name);
                out.push_str(",folder,");
                let _ = write!(out, "{},", node.bytes);
                write_size_bound(&mut out, node.bytes, node.unreadable);
                out.push(',');
                out.push_str(if node.unreadable > 0 { "true" } else { "false" });
                let _ = write!(out, ",{},{},", node.files, node.unreadable);
                write_csv_escape_text(&mut out, insp.verdict);
                out.push('\n');
            }
            let base_len = path_buf.len();
            for child in &node.children {
                push_display_path(&mut path_buf, &child.name);
                write_csv_escape_text(&mut out, &path_buf);
                out.push(',');
                write_csv_escape_text(&mut out, &child.name);
                out.push_str(",folder,");
                let _ = write!(out, "{},", child.bytes);
                write_size_bound(&mut out, child.bytes, child.unreadable);
                out.push(',');
                out.push_str(if child.unreadable > 0 {
                    "true"
                } else {
                    "false"
                });
                let _ = writeln!(out, ",{},{},", child.files, child.unreadable);
                path_buf.truncate(base_len);
            }
            for (name, bytes) in big_files {
                push_display_path(&mut path_buf, name);
                write_csv_escape_text(&mut out, &path_buf);
                out.push(',');
                write_csv_escape_text(&mut out, name);
                out.push_str(",file,");
                let _ = write!(out, "{bytes},");
                write_bytes(&mut out, *bytes);
                out.push_str(",false,1,0,\n");
                path_buf.truncate(base_len);
            }
            let big_sum: u64 = big_files.iter().map(|(_, b)| *b).sum();
            let rest_other = node.other_bytes.saturating_sub(big_sum);
            if rest_other > 0 {
                write_csv_escape_text(&mut out, &path_buf);
                out.push_str(",Files and small folders,other,");
                let _ = write!(out, "{rest_other},");
                write_bytes(&mut out, rest_other);
                out.push_str(",false,0,0,\n");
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
        out.push_str("Deleted (");
        write_plural_word(&mut out, r.deleted.files, "file", "files");
        out.push_str("): ");
        write_bytes(&mut out, r.deleted.bytes);
        out.push('\n');
    }
    if !r.recycled.is_empty() {
        out.push_str("Recycled (");
        write_plural_word(&mut out, r.recycled.files, "file", "files");
        out.push_str("): ");
        write_bytes(&mut out, r.recycled.bytes);
        out.push('\n');
    }
    if !r.kept.is_empty() {
        out.push_str("Kept: ");
        write_bytes(&mut out, r.kept.bytes);
        out.push('\n');
    }
    if !r.stopped || !r.in_use.is_empty() {
        out.push_str("Left, in use (");
        write_count(&mut out, r.in_use.count);
        out.push_str("): ");
        write_bytes(&mut out, r.in_use.bytes);
        out.push('\n');
    }
    for (label, t) in [
        ("Left, Windows refused", &r.denied),
        ("Left, changed since the scan", &r.changed),
        ("Left, the Bin can't take it", &r.no_bin),
    ] {
        if !t.is_empty() {
            out.push_str(label);
            out.push_str(" (");
            write_count(&mut out, t.count);
            out.push_str("): ");
            write_bytes(&mut out, t.bytes);
            out.push('\n');
        }
    }
    out.push_str("The scan measured: ");
    write_bytes(&mut out, r.measured);
    out.push('\n');
    if let Some(g) = r.free_gained() {
        if exp.letter.is_empty() {
            out.push_str("Free space: ");
        } else {
            out.push_str(exp.letter);
            out.push_str(" free space: ");
        }
        if g >= 0 {
            out.push('+');
            write_bytes(&mut out, g as u64);
        } else {
            out.push('-');
            write_bytes(&mut out, g.unsigned_abs());
        }
        out.push('\n');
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
                        ..Default::default()
                    }],
                    other_bytes: 4 << 30,
                    denied: false,
                    unreadable: 0,
                    ..Default::default()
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
                    ..Default::default()
                },
            ],
            other_bytes: 0,
            denied: false,
            unreadable: 3,
            ..Default::default()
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
                    ..Default::default()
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
                    ..Default::default()
                },
            ],
            other_bytes: 6 << 30,
            denied: false,
            unreadable: 2,
            ..Default::default()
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

        // Stopped receipts with pre-stop left tallies include each non-empty line.
        r.in_use.add("lock.tmp".into(), 4 << 20);
        r.denied.add("perm.tmp".into(), 2 << 20);
        r.changed.add("grew.tmp".into(), 3 << 20);
        r.no_bin.add("huge.tmp".into(), 5 << 20);
        let text_with_left = receipt_summary(&ReceiptExport {
            title: "Temp files",
            letter: "C:",
            receipt: &r,
        });
        assert!(
            text_with_left.contains("Left, in use (1): 4.00 MB"),
            "{text_with_left}"
        );
        assert!(
            text_with_left.contains("Left, Windows refused (1): 2.00 MB"),
            "{text_with_left}"
        );
        assert!(
            text_with_left.contains("Left, changed since the scan (1): 3.00 MB"),
            "{text_with_left}"
        );
        assert!(
            text_with_left.contains("Left, the Bin can't take it (1): 5.00 MB"),
            "{text_with_left}"
        );
    }

    #[test]
    fn csv_escape_text_handles_formula_prefixes_with_special_csv_chars() {
        assert_eq!(csv_escape_text(""), "");
        assert_eq!(csv_escape_text("plain"), "plain");
        assert_eq!(csv_escape_text("café"), "café");

        // Leading '\r' must trigger both formula neutralization and RFC 4180 quoting.
        assert_eq!(csv_escape_text("\rCMD"), "\"'\rCMD\"");
        assert_eq!(csv_escape_text("\r\"a,b\"\n"), "\"'\r\"\"a,b\"\"\n\"");

        for prefix in ['=', '+', '-', '@', '\t', '\r'] {
            let with_comma = format!("{prefix}a,b");
            assert_eq!(
                csv_escape_text(&with_comma),
                format!("\"'{prefix}a,b\""),
                "prefix {prefix:?} + comma"
            );
            let with_quote = format!("{prefix}a\"b");
            assert_eq!(
                csv_escape_text(&with_quote),
                format!("\"'{prefix}a\"\"b\""),
                "prefix {prefix:?} + quote"
            );
            let with_lf = format!("{prefix}a\nb");
            assert_eq!(
                csv_escape_text(&with_lf),
                format!("\"'{prefix}a\nb\""),
                "prefix {prefix:?} + LF"
            );
            let with_cr = format!("{prefix}a\rb");
            assert_eq!(
                csv_escape_text(&with_cr),
                format!("\"'{prefix}a\rb\""),
                "prefix {prefix:?} + CR"
            );
        }
    }

    #[test]
    fn push_display_path_preserves_windows_unix_and_empty_separators() {
        let cases = [
            ("", "Users", "Users"),
            (r"C:\", "Users", r"C:\Users"),
            ("C:", "Users", r"C:\Users"),
            (r"C:\Users", "alex", r"C:\Users\alex"),
            ("/", "var", "/var"),
            ("/var/log", "syslog", "/var/log/syslog"),
            ("/var/log/", "syslog", "/var/log/syslog"),
        ];
        for (parent, child, expected) in cases {
            let mut buf = String::from(parent);
            let saved = buf.len();
            push_display_path(&mut buf, child);
            assert_eq!(buf, expected, "parent={parent:?} child={child:?}");
            buf.truncate(saved);
            assert_eq!(buf, parent, "truncation must restore parent cleanly");
            push_display_path(&mut buf, "sibling");
            assert!(
                buf.ends_with("sibling") && !buf.contains(child),
                "sibling path must not retain prior child: {buf:?}"
            );
        }
    }

    #[test]
    fn size_bound_and_plural_word_cover_zero_singular_and_plural() {
        assert_eq!(fmt_size_bound(0, 0), "0 B");
        assert_eq!(fmt_size_bound(0, 1), ">= 0 B");
        assert_eq!(fmt_size_bound(12 << 30, 0), "12.0 GB");
        assert_eq!(fmt_size_bound(12 << 30, 1), ">= 12.0 GB");
        assert_eq!(fmt_size_bound(12 << 30, 42), ">= 12.0 GB");

        let mut out = String::new();
        write_plural_word(&mut out, 0, "folder", "folders");
        assert_eq!(out, "0 folders");
        out.clear();
        write_plural_word(&mut out, 1, "folder", "folders");
        assert_eq!(out, "1 folder");
        out.clear();
        write_plural_word(&mut out, 2, "folder", "folders");
        assert_eq!(out, "2 folders");
        out.clear();
        write_plural_word(&mut out, 1_234, "file", "files");
        assert_eq!(out, "1,234 files");
    }

    #[test]
    fn inspected_exports_cover_file_and_folder_variants_and_unix_paths() {
        let file_path = PathBuf::from("/var/log/app.log");
        let file_exp = InspectedExport {
            path: &file_path,
            verdict: "Log, \"rotated\"",
            consequence: "Safe to archive.",
            content: InspectedContent::File { size: 5 << 20 },
        };
        let file_summary = inspected_summary(&file_exp);
        assert_eq!(
            file_summary,
            "Inspected: /var/log/app.log\nVerdict: Log, \"rotated\"\nSize: 5.00 MB\nNote: Safe to archive.\n"
        );
        let file_csv = inspected_csv(&file_exp);
        assert_eq!(
            file_csv,
            "path,name,kind,size_bytes,size,lower_bound,files,unreadable_folders,verdict\n\
             /var/log/app.log,app.log,file,5242880,5.00 MB,false,1,0,\"Log, \"\"rotated\"\"\"\n"
        );

        let folder_path = PathBuf::from("/var/log/");
        let node = DirNode {
            name: "log".into(),
            bytes: 10 << 20,
            files: 1,
            newest: 0,
            children: vec![DirNode {
                name: "sub".into(),
                bytes: 4 << 20,
                files: 1,
                newest: 0,
                children: vec![],
                other_bytes: 0,
                denied: false,
                unreadable: 1,
                ..Default::default()
            }],
            other_bytes: 2 << 20,
            denied: false,
            unreadable: 1,
            ..Default::default()
        };
        let big_files = vec![("big.log".into(), 2 << 20)];
        let folder_exp = InspectedExport {
            path: &folder_path,
            verdict: "",
            consequence: "",
            content: InspectedContent::Folder {
                node: &node,
                big_files: &big_files,
            },
        };
        let folder_summary = inspected_summary(&folder_exp);
        assert!(
            folder_summary.contains("Files: 1 file\n"),
            "{folder_summary}"
        );
        assert!(
            folder_summary.contains("  sub  >= 4.00 MB  (1 folder unreadable)\n"),
            "{folder_summary}"
        );
        assert!(
            !folder_summary.contains("Files and small folders:"),
            "rest_other == 0 should be omitted: {folder_summary}"
        );

        let folder_csv = inspected_csv(&folder_exp);
        assert!(
            folder_csv.contains("/var/log/,log,folder,10485760,>= 10.0 MB,true,1,1,\n"),
            "{folder_csv}"
        );
        assert!(
            folder_csv.contains("/var/log/sub,sub,folder,4194304,>= 4.00 MB,true,1,1,\n"),
            "{folder_csv}"
        );
        assert!(
            folder_csv.contains("/var/log/big.log,big.log,file,2097152,2.00 MB,false,1,0,\n"),
            "{folder_csv}"
        );
    }

    #[test]
    fn large_tree_export_preserves_parity_and_prereserves_output_capacity() {
        let info = Drive {
            root: PathBuf::from(r"C:\"),
            label: "System".into(),
            kind: DriveKind::Internal,
            total: 1000 << 30,
            free: 400 << 30,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };
        // 50 top-level dirs * 100 children = 5,050 folder nodes.
        let children: Vec<DirNode> = (0..50)
            .map(|i| {
                let grandchildren: Vec<DirNode> = (0..100)
                    .map(|j| DirNode {
                        name: format!("d{j:03}"),
                        bytes: (j as u64 + 1) << 20,
                        files: (j as u64) + 1,
                        newest: 0,
                        children: vec![],
                        other_bytes: 0,
                        denied: false,
                        unreadable: if j % 17 == 0 { 1 } else { 0 },
                        ..Default::default()
                    })
                    .collect();
                DirNode {
                    name: format!("top{i:02}"),
                    bytes: 100 << 20,
                    files: 100,
                    newest: 0,
                    children: grandchildren,
                    other_bytes: 0,
                    denied: false,
                    unreadable: 0,
                    ..Default::default()
                }
            })
            .collect();
        let tree = DirNode {
            name: r"C:\".into(),
            bytes: 5000 << 20,
            files: 50_000,
            newest: 0,
            children,
            other_bytes: 0,
            denied: false,
            unreadable: 0,
            ..Default::default()
        };
        let root_files = vec![("pagefile.sys".into(), 4 << 30), ("small.txt".into(), 128)];
        let exp = DriveExport {
            letter: "C:",
            info: &info,
            tree: &tree,
            root_files: &root_files,
            status_label: "Complete",
        };

        let expected_nodes = 50 * 101;
        assert_eq!(count_dir_nodes(&tree.children), expected_nodes);

        let summary = drive_summary(&exp);
        let expected_summary_cap = 256 + expected_nodes * 48 + 40;
        assert_eq!(
            summary.capacity(),
            expected_summary_cap,
            "summary buffer should fit within initial pre-reserved capacity without reallocating"
        );
        assert!(summary.contains("  top00  100 MB\n"));
        assert!(summary.contains("    d000  >= 1.00 MB  (1 folder unreadable)\n"));
        assert!(summary.contains("  pagefile.sys  4.00 GB\n"));
        assert!(!summary.contains("small.txt"));

        let csv = drive_csv(&exp);
        let expected_csv_cap = 256 + expected_nodes * 144 + 96;
        assert_eq!(
            csv.capacity(),
            expected_csv_cap,
            "csv buffer should fit within initial pre-reserved capacity without reallocating"
        );
        // Header + drive row + 5,050 folder rows + 1 large root file row.
        assert_eq!(csv.lines().count(), 2 + expected_nodes + 1);
        assert!(csv.contains(r"C:\top00\d000,d000,folder,"));
        assert!(csv.contains(r"C:\top49\d099,d099,folder,"));
        assert!(csv.contains(r"C:\pagefile.sys,pagefile.sys,file,"));
        assert!(!csv.contains("small.txt"));
    }
}
