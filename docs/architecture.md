# Architecture

Mopper is a single native Windows executable written in Rust. The UI uses
[egui](https://github.com/emilk/egui) via `eframe` with the OpenGL (glow)
backend: no browser engine, no runtime to install. A wgpu renderer is also
compiled in for a memory experiment (`docs/performance.md`); one of the two
will be removed.

The scanner thread starts in `main()` *before* the window is created, so the
first findings are often ready by the time the first frame is drawn.

## Visual style

Water, on one screen (decisions 16 and 17). The full layout, palette and
copy rules are in `docs/wireframes.md`. In code, `app.rs` draws:

- **Header** (48 px): per-drive scan status and the *Cleans the thumbnail
  cache only* pill.
- **Left column** (300 px): free space, the tank, *Largest on C:* beside it
  (opens in place, one level at a time), other drives as small tanks.
- **Checklist**: *Windows-managed storage* (no checkboxes; buttons open the
  matching Windows tool, decision 18), then the two fixed groups. Rows grow
  to fit their consequence; a size is never cut or pushed off-screen.
- **Dock** (68 px): selection, projected free space, and the button. It is
  enabled only when something this build can clean is ticked (decision 24):
  *Clean 452 MB now* → *Cancel* / *Delete 452 MB for good* with "Can't be
  undone · only what the scan measured" → after cleaning, "Freed 440 MB on
  C:" and what was left. If the cleaner stops partway, the dock says
  "Cleaning stopped partway" and what it deleted before stopping. Changing
  the selection withdraws the question. Otherwise the button is disabled and
  names the disposition ("Free ~8.6 GB now · Recycle 1.12 GB").
- Below ~1100 px wide the left column becomes a strip above the list.

Clicks are collected in a `Clicks` struct while drawing and applied after
the frame, so drawing code only reads state.

## Modules (`src/`)

| File | Role |
|------|------|
| `main.rs` | Window setup, fonts (uses Windows' own Segoe UI when present). |
| `app.rs` | The whole UI: one screen (header, tank and largest folders, managed storage, the two groups, dock). |
| `model.rs` | Types shared by scanner and UI (`Finding`, `DirNode`, `Drive`, `ScanEvent`) and formatting helpers. |
| `walk.rs` | Parallel directory walker. Windows: `FindFirstFileExW` with `FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH`. |
| `scanner.rs` | Runs the scan phases on a background thread and streams `ScanEvent`s to the UI. |
| `rules.rs` | Catalog of known cache and temp locations, with consequence and evidence text, a stable `id` and the per-rule `cleanup` switch. `covers()` is the one file test shared by the scan and cleanup. |
| `clean.rs` | The only code that deletes (decision 24). Re-checks the rule; refuses if the folder or any folder above it (LOCALAPPDATA included) is a link; on Windows holds the folder open (no delete sharing) and checks with `GetFinalPathNameByHandleW` that it really is that folder; then deletes only files the scan measured (`Finding::seen`) that still pass `covers()` and are no bigger than measured. Files that are in use, refused by Windows, or new or grown since the scan are left and listed in the `Receipt`. Each deletion is logged as it happens, so a cleaner that stops partway still reports what it deleted. Runs on its own thread. |
| `leftovers.rs` | Finds folders that look like they belong to apps that are no longer installed. Ownership is checked against installed programs, Store apps and Start menu shortcuts. |
| `knowledge.rs` | Explains any folder you click: Windows folders, installed apps, user folders, unknowns. |
| `pace.rs` | Decision 23: when scanner threads run at normal priority and when they drop to background mode. |
| `heapstats.rs` | Experiment-only heap counter (`--features heap-stats`). |
| `report.rs` | `mopper --report <file>`: the same scan without a window; writes timings and findings to a text file. |
| `platform.rs` | OS calls: drives, free space, installed apps (registry, Store packages), Recycle Bin size, memory use, background I/O priority, opening Explorer and Windows settings pages (`WinTool`). Non-Windows stubs exist so the code builds and tests on Linux. |

## Scan phases

The scan is ordered for **time to first useful result** (decision 6A):

1. **Drives** — list drives, sizes, free space, Recycle Bin size. Instant.
2. **Caches & temporary files** — size each known location from `rules.rs`.
   These are small, targeted walks, so the first finding usually appears in
   well under a second.
3. **App leftovers** — read the installed-programs list, Store packages and
   Start menu shortcuts, then compare them with folders in `AppData`,
   `ProgramData` and `Program Files`. Cache bytes inside a leftover are
   subtracted using the exact per-folder sizes recorded in phase 2.
4. **Full drive walk** — C: first, then other internal drives (decision 7A).
   Each top-level folder appears in *Largest on C:* as soon as it finishes.

## Keeping the PC responsive (decisions 6C and 23)

* `pace.rs` decides how hard the scan pushes. A monitor thread checks every
  250 ms, only while a scan runs:
  - you typed or clicked in the last 2 s (`GetLastInputInfo`), or
  - other programs write more than 20 MB/s (PDH `\Process(*)\IO Write
    Bytes/sec`, summed without Mopper and Windows' own System, Registry and
    Memory Compression processes; it must stay under for 2 s before the scan
    speeds up again). Whole-disk writes can't be used: listing folders makes
    Windows write metadata by itself (4,000+ writes/s on the owner's PC,
    booked to no program), and counting it made the scan slow itself down.
  If either is true, scanner threads enter Windows **background mode**
  (`THREAD_MODE_BACKGROUND_BEGIN`: low CPU, I/O and memory priority).
  Otherwise they run at normal priority.
* Each scanning thread checks the shared state before listing a folder (one
  atomic load); it makes a system call only when the state changes.
* Scanner threads always keep **low memory priority**, so pages they read are
  dropped first when RAM is short.
* The window's status line says "going slower while you use the PC" or
  "… while another app writes to disk" when it backs off.
* The worker pool is capped at half the CPU cores (2 minimum, 6 maximum).
* The UI repaints only when a scan event arrives or you interact, plus a
  500 ms tick while a drive is being walked (for the file counter). At idle
  it draws nothing: 0 CPU ticks over 5 s in the Linux demo.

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
  `C:\Windows\WinSxS`, which *Largest on C:* explains when opened.
* Sizes are logical sizes, not size on disk (compression is ignored).
* Every finding carries the `Scope` it was measured with (age limit, file
  name test). Cleanup applies the same scope, and for named-file scopes it
  also deletes only the files the scan measured, at no more than their
  measured size, so it never deletes more than the button showed. Rules with
  an age limit report the newer bytes they left out; a file whose timestamp
  can't be read never counts as old.
* A cache too small for its own row (under 1 MB) stays counted in the app
  leftover around it, so its bytes always appear somewhere.
