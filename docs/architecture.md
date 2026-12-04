# Architecture

Mopper is a single native Windows executable written in Rust. The UI uses
[egui](https://github.com/emilk/egui) via `eframe` with the OpenGL (glow)
backend: no browser engine, no runtime to install.

The scanner thread starts in `main()` *before* the window is created, so the
first findings are often ready by the time the first frame is drawn.

## Visual style

iOS-inspired (user request): the grouped-list look of iOS Settings.

- Light grouped background (`#F2F2F7`) with white inset cards, 12 px corners.
- Small uppercase grey headers above each card ("RECOMMENDED", "REVIEW",
  "IF YOU REMOVE THIS").
- iOS system colours: blue `#007AFF` tint, green `#34C759` for caches,
  orange `#FF9500` for leftovers, indigo for personal data, red for "never remove".
- Round selection circles instead of checkboxes, hairline separators inset
  from the left, grey chevrons, a rotating disclosure chevron on groups,
  Settings-style icon tiles, capsule buttons and a segmented control for drives.
- Windows' own Segoe UI font is used when present.

## Modules (`src/`)

| File | Role |
|------|------|
| `main.rs` | Window setup, fonts (uses Windows' own Segoe UI when present). |
| `app.rs` | The whole UI: drive bars, the two overview groups, the explorer, the inspector. |
| `model.rs` | Types shared by scanner and UI (`Finding`, `DirNode`, `Drive`, `ScanEvent`) and formatting helpers. |
| `walk.rs` | Parallel directory walker. Windows: `FindFirstFileExW` with `FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH`. |
| `scanner.rs` | Runs the scan phases on a background thread and streams `ScanEvent`s to the UI. |
| `rules.rs` | Catalog of known cache and temp locations, with consequence and evidence text. |
| `leftovers.rs` | Finds folders that look like they belong to apps that are no longer installed. |
| `knowledge.rs` | Explains any folder you click: Windows folders, installed apps, user folders, unknowns. |
| `report.rs` | `mopper --report <file>`: the same scan without a window; writes timings and findings to a text file. |
| `platform.rs` | OS calls: drives, installed apps (registry), Recycle Bin size, memory use, background I/O priority, opening Explorer. Non-Windows stubs exist so the code builds and tests on Linux. |

## Scan phases

The scan is ordered for **time to first useful result** (decision 6A):

1. **Drives** — list drives, sizes, free space, Recycle Bin size. Instant.
2. **Caches & temporary files** — size each known location from `rules.rs`.
   These are small, targeted walks, so the first finding usually appears in
   well under a second.
3. **App leftovers** — read the installed-programs list, then compare it with
   folders in `AppData`, `ProgramData` and `Program Files`.
4. **Full drive walk** — C: first, then other internal drives (decision 7A).
   Each top-level folder appears in the explorer as soon as it finishes.

## Keeping the PC responsive (decision 6C)

* Scanner threads put themselves in Windows **background mode**
  (`THREAD_MODE_BACKGROUND_BEGIN`), which lowers their CPU, I/O and memory
  priority. Your foreground apps and games win every contention.
* The worker pool is capped at half the CPU cores (2 minimum, 6 maximum).
* The UI repaints only while something changes, at most ~8 times a second
  during a scan.

## Keeping memory low

The size tree keeps only folders of **1 MB or more**. Smaller folders and
individual files are folded into their parent's "other" total. Memory
therefore scales with the number of *large* folders (thousands), not the
number of files (millions).

## Accuracy notes

* Junctions and symbolic links are not followed, so nothing is counted twice
  through a link. Cloud tags (OneDrive) are followed.
* OneDrive "online-only" files are listed separately as cloud bytes: they have
  a size but use no space on this PC.
* NTFS hard links are counted once per link. This mainly affects
  `C:\Windows\WinSxS`, which the inspector explains.
* Sizes are logical sizes, not size on disk (compression is ignored).
