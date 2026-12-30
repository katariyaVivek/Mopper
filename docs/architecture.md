# Architecture

Mopper is a single native Windows executable written in Rust. The UI uses
[egui](https://github.com/emilk/egui) via `eframe` with the OpenGL (glow)
backend: no browser engine, no runtime to install. A wgpu renderer can be
built in for the memory experiment (`docs/performance.md`) with the Cargo
feature `wgpu`; the shipped build leaves it out (decision 26).

The scanner thread starts in `main()` *before* the window is created, so the
first findings are often ready by the time the first frame is drawn.

## Visual style

Water, on one screen (decisions 16 and 17). The full layout, palette and
copy rules are in `docs/wireframes.md`. In code, `app.rs` draws:

- **Header** (48 px): per-drive scan status and the *Cleans only when you
  confirm* pill (*Cleans the thumbnail cache only* with decision 25 off).
  While a scan is running, an inline *Stop* link sits beside the status to
  halt it cooperatively without writing incomplete totals to history. Once
  nothing is being scanned, cleaned, retried, or uninstalled, a *Scan again*
  link sits left of the status (only where it fits beside the name).
- **Left column** (300 px): free space, the tank, *Largest on C:* beside it
  (opens in place, one level at a time, with an *Inspect* link on opened
  folders, plus inline *Copy summary* and *Copy CSV* links once scanned),
  *Choose folder…* ("or drag any folder here") beneath it, and other drives as
  small tanks.
- **Checklist**: *Inspected folder* (when open via `mopper.exe <path>`,
  dropping a folder onto `mopper.exe`, window drag-and-drop, *Choose
  folder…*, *Inspect*, or clicking a *Drive map* block; information only, no
  checkboxes, unlimited depth), *Drive map* (collapsible recessed squarified
  treemap rendered from the in-memory `DirNode` tree and root files via
  `treemap.rs`, read-only), *Free up space* (collapsible recessed target-size
  planner computed from in-memory scan data via `planner.rs`; *Tick safe items*
  selects only verified, preselectable, cleanable findings and routes cleanup
  through the dock), *Duplicate large files* (collapsible recessed on-demand,
  strictly read-only card backed by `duplicates.rs` showing byte-for-byte
  identical files over 50 MiB with *Show in Explorer*), *What grew*,
  *Windows-managed storage* (no
  checkboxes; buttons open the matching Windows tool, decision 18), then the
  two fixed groups. Rows grow to fit their consequence; a size is never cut or
  pushed off-screen.
- **Dock** (68 px): selection, projected free space, and the button. It is
  enabled only when something this build can clean is ticked (decisions 24
  and 25; `Rule::may_clean`): *Clean 452 MB now* → *Cancel* / *Delete 452 MB for
  good* with "Can't be undone · never more than shown · rebuilt when needed"
  in Caution on the second line → after cleaning, "Freed 440 MB on C:" and
  what was left. With recycling (decision 25) the button reads
  *Recycle 1.2 GB* or *Free 452 MB now · Recycle 1.2 GB*, the question names
  what can and can't be undone, and the result says the Bin must be emptied
  to free the space. While cleaning, the second line shows what has been
  deleted and recycled so far alongside a *Stop* button that halts between
  items without interrupting an in-flight deletion or recycle call. If the
  cleaner stops partway, the dock says "Cleaning stopped partway" and what it
  logged before stopping. Changing the selection withdraws the question.
  When Clean, Recycle, or *Scan again* is disabled by another active
  operation (such as *Retry as administrator* or an uninstall), hover text
  and inline notes name the blocking operation. When only rows this build
  doesn't clean are ticked (with decision 25 on, only a row no cleaning rule
  covers), the button is disabled and names the disposition ("Free
  ~8.6 GB now · Recycle 1.12 GB"). After cleaning, a *Scan again* button
  sits beside the main one (disabled, with the reason on hover, while a
  scan is still running). Text left of the buttons is measured:
  lower-priority parts of the second line, and the note, are dropped whole
  when they don't fit; no amount is ever cut.
- **Rows** Mopper never cleans (a rule with a `hold` reason: Windows temp
  and Update downloads need an administrator; Spotify) have no checkbox and
  show the reason, with a link to Storage settings where it cleans them. A
  size with unreadable folders inside is shown as "≥" (decision 20).
- Below ~1100 px wide the left column becomes a strip above the list.

Clicks are collected in a `Clicks` struct while drawing and applied after
the frame, so drawing code only reads state.

## Modules (`src/`)

| File | Role |
|------|------|
| `main.rs` | Window setup, fonts (uses Windows' own Segoe UI when present), and `args_os` launch-path parsing (passes an optional positional folder/drive path to `MopperApp::new`, which waits for `ScanEvent::Drives` before opening through `open_inspect(..., false)`). `mopper --version` / `-V` prints the version; `mopper --measure-as-admin <pipe> <pid>` runs only the *Retry as administrator* helper (`elevated.rs`) and exits: no window, no scan; `mopper --report` runs the headless report (`report.rs`). |
| `app.rs` | The whole UI: one screen (header, layered gradient tank and largest folders, managed storage, the two groups, *Installed apps*, history, dock), cubic-eased clipped disclosures, rotated chevrons, and active progress sweeps. |
| `motion.rs` | Shared motion tokens (cubic ease-out durations for tank levels, projection fades, disclosures, chevrons, and active progress sweeps) that collapse to `0.0` when OS reduced motion is active, settling to exact terminal states with zero idle repaints. |
| `a11y.rs` | Shared AccessKit and `WidgetInfo` helpers for custom-painted controls (buttons, toggle buttons, links, tri-state checkboxes, disclosure rows, and throttled live status/alert regions). |
| `errors.rs` | Shared user-facing error boundary (`UserError`) and OS/COM error classifier (`classify_io_error`, `io_error_from_hresult`). Translates raw `std::io::Error`, Win32/pipe errors, and COM `HRESULT` codes into consequence-first plain English while keeping raw diagnostics in `technical` for collapsed *Technical details* disclosures. |
| `model.rs` | Types shared by scanner and UI (`Finding`, `DirNode`, `Drive`, `ScanEvent`) and formatting helpers. Sizes are written as Windows writes them, three significant digits, rounded before the precision is chosen ("100 GB", not "100.0 GB"; "0.98 TB", not "1000 GB"). The window uses `amount`, which puts a no-break space between number and unit so wrapped text never splits an amount; `fmt_bytes` (plain space) is for the report. |
| `walk.rs` | Parallel directory walker. Windows: `FindFirstFileExW` with `FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH`. A folder Windows refuses before listing anything (access denied) is noted in `Walker::denied` when asked, so *Retry as administrator* can measure it without counting anything twice; a folder that fails partway is counted as far as it got and not noted. |
| `elevated.rs` | *Retry as administrator* (decision 20). Mopper creates a named pipe (`FILE_FLAG_FIRST_PIPE_INSTANCE`, one instance, `PIPE_REJECT_REMOTE_CLIENTS`, overlapped), then starts itself with `ShellExecuteExW` verb `runas` (COM initialised on that thread, the prompt over Mopper's window) as `--measure-as-admin <pipe> <pid>`. Each pipe wait is bounded by `WaitForMultipleObjects` watching the overlapped I/O event, a parent cancel event, and the helper process handle (up to 60 s idle timeout per I/O wait), checks the client's process ID against the helper's, sends the folders (with each row's age limit), and streams one `Measured` per folder back (bytes, files, newest, folders still unreadable, whether the folder itself could be listed) so the UI shows live folder progress and can cancel cooperatively. The helper accepts only a pipe named like Mopper's, opens it with `SECURITY_IDENTIFICATION` (Mopper can't act as it), checks that the pipe's server is the given process, refuses a malformed request, before each folder checks that it is on a local drive and that neither it nor any folder above it is a junction or symbolic link (cloud placeholders are allowed, as in the scan; `platform::check_link_chain`), then holds it open (`platform::pin_no_links`, no delete sharing, final path checked) while measuring it (a folder that fails this comes back as still unreadable), watches for a parent cancel byte or disconnect via non-blocking `PeekNamedPipe`, measures with the same `Walker` as the scan (no tree kept), and exits. Runs on its own thread (`mopper-retry`); the window polls it. Off Windows, `retry` says it only works on Windows and `available()` is false. |
| `scanner.rs` | Runs the scan phases on a background thread and streams `ScanEvent`s to the UI; then does what the window asks (`Command::ScanDrive`, `Command::RescanDriveTree`, `Command::Rescan`, `Command::Stop`) until Mopper closes. `RescanDriveTree` walks one already-scanned drive again and refreshes its free space and Recycle Bin (`ScanEvent::DriveSpace`) without repeating the cache and leftover scans, so checklist rows are never duplicated. Each pass emits `ScanEvent::KnownDirs` (with Windows Shell-resolved personal folders) before `ScanEvent::Drives` so the UI and `--report` avoid duplicate shell queries on startup. Stopping a scan cancels the active pass (`ScanEvent::Stopped` for the initial pass, `ScanEvent::DriveScanStopped` for a per-drive scan) while keeping the scanner thread ready for *Scan again*. Per-drive scans finish with `ScanEvent::DriveScanDone` rather than global `ScanEvent::Done`. `serve` takes the drive list and known folders as functions, read afresh for each scan, so tests run a real scanner thread over a test folder. Folders Windows refused outright go to the window with each finding (`Finding::denied`) and each drive (`ScanEvent::DriveDone::denied`). |
| `treemap.rs` | Pure, read-only squarified treemap layout engine operating directly on in-memory `DirNode` trees and `DriveState::root_files` with zero disk I/O. Produces deterministic, non-overlapping local rectangles, enforces the 24 px minimum clickable target size by folding small items into a single non-clickable *Other* block, propagates unreadable lower-bound counts, and bounds nested folder subdivision depth. |
| `planner.rs` | Pure, read-only space recovery planner operating strictly on in-memory scan data with zero disk I/O, zero writes, and zero program launches. Parses plain-English size targets (`B` through `TB`/`TiB`) and builds a deterministic safest-first `SpacePlan` across three tiers (safe cleanable findings, verified opt-in/held findings, and uncertain/manual guidance including Windows-managed storage, removable apps, and overlap-deducted large folders), excluding kept personal data and separating immediate deletions from Recycle Bin moves. |
| `duplicates.rs` | On-demand, strictly read-only duplicate large file scanner (`size > 50 MiB`) with zero external crate dependencies. Runs a four-stage pipeline: parallel `walk::list_dir` size bucketing (zero per-file allocations or syscalls at or below threshold, skipping links and cloud-only placeholders), hard-link deduplication via `platform::query_file_allocation` (excluding files without identity so extra space is never over-claimed), 64 KiB head+tail partial fingerprinting, and full byte-for-byte verification with reusable 256 KiB buffers, obeying `pace::obey()` and cooperative cancellation between chunks. |
| `rules.rs` | Catalog of known cache and temp locations, with consequence and evidence text, a stable `id` and the per-rule `cleanup` switch. `covers()` is the one file test shared by the scan and cleanup; `match_path()` matches paths statically against the catalog without disk I/O for the folder inspector. |
| `clean.rs` | The only code that deletes or recycles (decisions 10, 24 and 25; `rules::DECISION_25` switches 25 off again). A cleanup batch shares a fresh `CleanBatch` created on the `mopper-clean` thread and dropped when the batch ends, so Chromium cache discovery, leftover candidates, installed apps/shortcuts, and the running process snapshot are each fetched lazily at most once per finding and refreshed for each subsequent finding. Per finding: checks the rule (`Rule::may_clean`, scope, disposition) and that the folder is still where the rule points (Chromium caches and leftovers are found again; a leftover must still match no installed app or shortcut); refuses while a program that uses the data runs (`Rule::close_first`, a known Chromium app's programs, or for a leftover any program started from inside it), listing programs with `platform::running_processes` (only for a rule that closes an app first or that recycles; if the list can't be read, `Refused::CantCheckRunning` and nothing is touched); folders a running program was started from are left. Whole cache folders are deleted file by file through checked handles, only files created and changed before `Finding::measured_at`, within a byte budget equal to what the button showed; every subfolder is held open while Mopper works in it. Recycling uses `platform::Recycler` (the shell's `IFileOperation`, no UI, a progress sink that stops any item Windows can't recycle): a folder goes as one item only when fully read and unchanged, with no links or cloud-only files; otherwise Mopper goes in. Leftovers keep their personal data (unless included) and caches with their own row. Each deletion and recycled item is logged as it happens (`Log`); the `Receipt` counts items, files and bytes deleted, recycled, kept and left (in use, refused, changed, no room in the Bin). For the thumbnail cache (decision 24): Re-checks the rule; refuses if the folder or any folder above it (LOCALAPPDATA included) is a link (`Refused::Linked`, which says a deliberate setup such as AppData moved to another drive is refused too); on Windows holds the folder open (no delete sharing) and checks with `GetFinalPathNameByHandleW` that it really is that folder. Then, for each file the scan measured (`Finding::seen`) that still passes `covers()`: opens it with delete access and only read sharing (no one else can write, rename or delete it while it is open), reads size, link count and attributes from that handle, checks its final path again, and deletes it through the same handle (`FileDispositionInfoEx`, POSIX semantics, falling back to `FileDispositionInfo`). A file that is bigger than measured, no longer a plain file, a hard link, in use, read-only or refused by Windows is left and listed in the `Receipt`. A same-name file no bigger than measured is deleted: the byte cap holds, the file's identity is not checked. A folder listing or file details that fail partway are reported, not skipped silently. Each deletion is logged as it happens, so a cleaner that stops partway still reports what it deleted. Runs on its own thread. |
| `history.rs` | Opt-in history (decision 19): the only code that writes anything Mopper keeps, `%LOCALAPPDATA%\Mopper\history.txt`, and only after *Turn on history*. A text file (`mopper-history 1`, then tab-separated lines: `on <time>`, `s <time> <basis> <bytes> <name>`, `c <time> <basis> <before> <left> <name>`), written to `history.tmp` with `create_new` and renamed over, never through a link (`folder_state`). `measured` picks what may be kept: catalog findings (`key_of`; leftovers and layout-only caches are named after folders and never kept), each walked drive's used space and standard folders found in its tree, all only when complete. `History::changes` compares each with the same name and basis on an earlier local day: the earliest kept, or the last cleaning after it. One entry per name per day; 60 days of scans; nothing over a year old. Dates come from `platform::local_date`. Saves, *Forget history* and loads (including the initial startup check) run in order on one background thread (`mopper-history`, `HistoryWorker`) so the window never waits on the disk; a queued save is dropped when *Forget history* is clicked, and the queue is drained and the thread joined when Mopper closes. |
| `leftovers.rs` | Finds folders that look like they belong to apps that are no longer installed. Ownership is checked against installed programs, Store apps and Start menu shortcuts, and categorized protected folder lists (`ProtectedKind`, `protected_kind`) are shared with `knowledge.rs`. `scanner::leftover_finding` turns one candidate into a row (measured, personal data found, cache rows subtracted); the scan and `uninstall.rs` both use it. |
| `uninstall.rs` | Uninstall an app, then clean what it left (decision 27). `Os` holds the three ways it reaches Windows (start the uninstaller, is the app still listed, what is installed now), so the window's tests swap them. `left_behind` takes the app and what is installed once Windows no longer lists it: the leftover candidates (`leftovers::candidates`) that belong to the app (its install folder from `own_folder`, or a matching name) and to no app still installed become rows with the reason first in their evidence and `Finding::left_by` set; those another app still matches are returned as `shared`; an install folder outside the places leftovers are looked for is `elsewhere`, shown only. In the window (`app.rs`) the flow is a `Stage`: `Ask` → `Starting` (thread `mopper-uninstall`, `platform::start_uninstaller`) → `Waiting` (checked once a second from the frame loop, gone for `SETTLE` = 3 s) → `Looking` (thread `mopper-left`) → `Found`, or a `Note`. *Recycle* runs `clean.rs` on exactly the rows found (`start_cleaning_these`). |
| `knowledge.rs` | Explains any folder you click using `rules::match_path`, categorized `leftovers::protected_kind` entries, `AppData\Local\Programs` container handling, `AppData\LocalLow`, `Program Files` subfolders, installed apps, user profile folders, and truthful fallbacks. |
| `pace.rs` | Decision 23: when scanner threads run at normal priority and when they drop to background mode. |
| `heapstats.rs` | Experiment-only heap counter (`--features heap-stats`). |
| `report.rs` | `mopper --report <file>`: the same scan without a window; validates the target file before scanning (never overwrites, decision 22) and writes redacted timings, metrics, and per-group totals to a text file. Pass `--include-paths` to include individual findings and raw local paths (with a privacy warning banner). |
| `export.rs` | Pure read-only clipboard formatters (zero disk writes) converting in-memory scanned drives, inspected folders/files, and cleanup `Receipt` records into plain-text summaries and formula-safe RFC 4180 CSV for the inline *Copy summary*, *Copy CSV*, and *Copy receipt* links. |
| `preview.rs` | On-demand, read-only, bounded scoped file preview (`PREVIEW_LIMIT = 200` largest matched files) for expanded finding rows and post-uninstall leftovers. Named-file rules (`Scope::only_files`) read directly from `Finding::seen` with zero disk I/O; whole-folder and age-filtered findings walk on a cancellable background thread (`mopper-preview`) using the exact `rules::covers`, `Scope`, `measured_at`, `exclude`, `personal`, no-link, and no-cloud rules enforced by `clean.rs`. |
| `platform.rs` | OS calls: drives, free space, whether Mopper runs as administrator (`is_elevated`, the token's elevation), installed apps (registry, Store packages), running programs (Toolhelp snapshot and `QueryFullProcessImageNameW`; `/proc` on Linux), the Recycle Bin (`Recycler`; its size), memory use, background I/O priority, opening Explorer and Windows settings pages (`WinTool`), native folder picking (`pick_folder` via `IFileOpenDialog` with `FOS_PICKFOLDERS`), link-safe path inspection (`inspect_path_kind`), path normalization and ancestor breadcrumbs (`normalize_inspect_path`, `ancestor_paths`), and an app's uninstaller: `uninstall_command` reads the entry now (`msiexec.exe /x {code}` from System32 for a Windows Installer product, else `UninstallString` with `%variables%` expanded, never the quiet one; `NoRemove` refuses), `split_command` splits it without ever running a program the line doesn't name, `start_uninstaller` starts it with `ShellExecuteExW` (no verb, so Windows asks for permission only when the uninstaller needs it; COM initialised on that thread, over Mopper's window), and `still_listed` says whether the entry is still there (only "not found" is gone). On Linux `MOPPER_FAKE_APPS` stands in, with a marker file per app. `fixed_disk_kind` decides whether a "fixed" drive is internal (bus type and hot-plug, decision 7); `KnownDirs::only_on` keeps the known folders on given drives. Non-Windows stubs exist so the code builds and tests on Linux. |

## Scan phases

The scan is ordered for **time to first useful result** (decision 6A):

1. **Drives** — list drives, sizes and free space for local/removable drives;
   mapped network drives defer volume space and label queries until opt-in so
   offline shares never stall startup. Instant. Internal drives' Recycle Bin
   sizes are measured asynchronously on the scanner thread pool after
   `ScanEvent::Drives` is sent and complete before `ScanEvent::Done`. `platform::fixed_disk_kind` is an allow-list: a
   "fixed" drive is internal only on a bus inside the PC (SATA, ATA, ATAPI,
   SAS, SCSI, SSA, RAID, Storage Spaces, SCM, UFS, a VM's virtual disk) or
   an NVMe that Windows says can't be hot-plugged. Anything else (USB, SD,
   MMC, FireWire, hot-pluggable NVMe, iSCSI, Fibre Channel, VHD, unknown,
   unreported or unrecognised) is treated as removable; the drive Windows
   runs from is always internal. The bus and hot-plug answer are kept on the
   `Drive` and printed by `--report`. The known folders (`KnownDirs`) are
   then narrowed to internal drives, so phases 2–3 list nothing on a USB or
   network drive or a `\\server\share` path, e.g. a redirected AppData
   (decision 7). Known folders on no listed drive are sent as
   `ScanEvent::Unlisted`; the window shows them as *Not counted* under the
   drive list (and in the narrow layout's strip), and `--report` lists them.
2. **Caches & temporary files** — expand the catalog rules from `rules.rs`
   (up to the last named-file rule) and reserve non-overlapping paths in rule
   priority order so earlier rules keep ownership (paths are normalized once
   when reserved). Non-recursive named-file checks (such as the thumbnail
   cache) run first so the first finding usually appears in well under a second.
   Once the fast checks finish, the remaining rules (including wildcard ones
   such as Store app caches), Chromium cache discovery, and recursive cache
   walks run concurrently on the scanner thread pool alongside app discovery
   (installed programs across the three Registry Uninstall hives, Store
   packages, Start menu shortcuts, and candidate app folders), streaming each
   finding and `ScanEvent::InstalledApps` as soon as it finishes.
3. **App leftovers** — once both the recursive cache walks and overlapped app
   discovery complete, compare the discovered folders in `AppData`,
   `ProgramData` and `Program Files` against installed programs, Store packages
   and Start menu shortcuts. Cache bytes inside a leftover are subtracted using
   the exact per-folder sizes recorded in phase 2.
4. **Full drive walk** — C: first, then other internal drives (decision 7A).
   Each top-level folder appears in *Largest on C:* as soon as it finishes.
5. **On request** — when you click Scan for a USB or network drive, or rescan a
   stopped or failed internal drive (`Command::ScanDrive`), Mopper first queries
   a network drive's volume label, total capacity and free space
   (`platform::drive_volume_info`, emitting `ScanEvent::DriveInfo`), walks the
   drive, then reads its Recycle Bin (for internal and removable drives, not
   network drives) and runs phases 2–3 for known folders on that drive.
   Per-drive scans wait while cleaning, cleanup confirmation, *Retry as
   administrator*, an uninstall, a restart, or a scan stop is active, and emit
   drive-scoped `ScanEvent::DriveScanDone` / `ScanEvent::DriveScanStopped`
   events so non-internal or partial rescans never overwrite initial-pass
   completion or stop state. Once every internal drive reaches `Done` after a
   stopped initial pass, `DriveScanDone` clears the stopped scan state, marks
   the initial pass complete, and resumes history recording.
   Before that click, the only things read about a USB drive are its volume
   details (size, free space, name) and its bus type; for a mapped network
   drive, only its drive letter and type (`DRIVE_REMOTE`) are read. Known folders
   on a `\\server\share` path are never read; there is no opt-in for
   them, and the window names them as *Not counted* (phase 1).
6. **Scan again** (`Command::Rescan`, offered once nothing is being
   scanned or cleaned) — the same scanner thread sends `Restarted`, lists
   the drives and known folders afresh, and runs phases 1–4 again. The
   window drops everything from the last scan when you click, and ignores
   events until `Restarted` arrives, so nothing the old scan sent late can
   land in the new list. Drives that wait for *Scan* wait again: a drive
   letter alone doesn't say it is the same drive. Rows come in the new
   scan's order; decision 12 is about rows moving on their own, and this is
   a new list you asked for.
7. **Retry as administrator** (decision 20, offered under *Largest on C:*
   when Windows refused folders and nothing else is running) — after
   Windows' prompt, a helper copy of Mopper running as administrator lists
   only those folders (`elevated.rs`) and the window adds what it measured:
   each folder's size goes into the drive's tree (its own entry when it is
   1 MB or more and directly inside a folder the tree shows, otherwise into
   the nearest folder the tree has), and into rows Mopper never cleans.
   Rows Mopper cleans keep the size cleaning can reach. A folder an
   administrator can't list either keeps its "≥". The scan, *Scan again*
   and *Clean* wait for it; it waits for them.
8. **History** (decision 19, only once turned on) — when the first pass
   ends (`Done`), the window works out what changed since earlier days and
   adds this scan's sizes to the history file; a drive walked later (opt-in)
   is added when its own scan ends. Each part of a scan is added once;
   *Scan again* starts over. After cleaning, what each row had and has left
   is added too.
9. **Uninstall** (decision 27, only when you ask, after the first pass) —
   Mopper starts the app's own uninstaller and checks once a second whether
   Windows still lists it. Once it has been gone for 3 seconds, a thread
   reads the installed apps again and runs phase 3 for that app alone, on
   drives Mopper may read (decision 7): its folders that no installed app
   still matches are added to *App leftovers*, unticked, and offered for
   recycling under the app's row. *Scan again* waits while an uninstall is
   under way.
10. **On-demand folder inspection** (drag-and-drop, *Choose folder…* via
    `mopper-pick`, or *Inspect* from *Largest on C:*) — checks drive consent
    before reading anything on an unscanned external/network drive or
    unlisted path (showing an inline *Measure this folder* prompt), checks
    the target without following junctions or symlinks (`inspect_path_kind`),
    and measures the targeted folder on a dedicated cancellable background
    thread (`mopper-inspect`) using `Walker` with `keep_min = 0` so folders
    under 1 MiB appear with no depth cap. Cached `DriveState.tree` data is
    reused only as an immediate preview when the folder is already above
    1 MiB. Cloud-only files are counted apart (`DirNode::cloud_files`,
    `cloud_bytes`), never in `bytes`. *Check space on disk* runs
    `platform::sample_disk_space` on its own cancellable thread
    (`mopper-disk-space`), only for the inspected folder and only when
    clicked: it asks Windows for each file's allocated size and link count
    without opening its contents, follows no links and downloads nothing.
    Closing the card cancels any active walk or space check, frees its
    temporary `DirNode`, and returns to zero idle repaints.
11. **On-demand largest files & types** (collapsed *Largest files & types*
    card under *Largest on C:*) — read-only, leaves the default Phase 4
    `Walker::walk_at` path untouched. Enforces drive consent on unscanned
    removable or network drives (decision 7), then runs a dedicated
    cancellable worker (`mopper-largest-files`) that walks folders in
    parallel on its own short-lived pool (`mopper-largest-N`, as many threads
    as the scan) over `walk::list_dir` with adaptive pacing (`pace::obey()` /
    `pace::enter_active()`). Each branch collects up to 50 largest non-cloud,
    non-link files (≥ 50 MiB) in a bounded min-heap and bytes by coarse
    category and top extensions, without per-file heap allocations (extensions
    are read straight from the UTF-16 name); branches are then merged, equal
    sizes ordered by path. Closing the card, clicking *Cancel*, switching drives,
    or running *Scan again* cancels the worker, frees temporary state, and
    returns to zero idle repaints.
12. **On-demand duplicate large files** (collapsed *Duplicate large files* card
    in the checklist below *Free up space*, decision 29) — strictly read-only,
    never started automatically. Enforces `drive_needs_consent` on unscanned
    removable or network drives (decision 7), then spawns `mopper-duplicates`
    running `duplicates::scan_duplicates` inside `run_in_paced_pool`
    (`mopper-dupes-N`). Stage 1 walks the drive in parallel over `walk::list_dir`
    with zero per-file allocations or syscalls for files at or below 50 MiB,
    skipping symlinks/junctions and cloud-only placeholders. Stage 2 queries
    `platform::query_file_allocation` on multi-file size buckets to collapse
    hard links to one copy and exclude files without available identity. Stage 3
    re-checks `query_file_allocation` immediately before reading the first and
    last 64 KiB into a reusable buffer. Stage 4 compares remaining candidates
    byte for byte in 256 KiB chunks with two reusable buffers, calling
    `pace::obey()` and checking cancellation between chunks and verifying exact
    file lengths. Clicking *Stop*, pressing Escape, collapsing the card,
    switching drives, or rescanning cancels the worker immediately and ignores
    any stale results from stopped or replaced scans; settled states trigger
    zero idle repaints.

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
  through a link, and links themselves count for nothing. Cloud tags
  (OneDrive) are followed.
* OneDrive "online-only" files are excluded from local byte totals: they have
  a size but use no space on this PC.
* NTFS hard links are counted once per link. This mainly affects
  `C:\Windows\WinSxS`, which *Largest on C:* explains when opened.
* Sizes are logical sizes, not size on disk (compression is ignored).
* Every finding carries the `Scope` it was measured with (age limit, file
  name test). Cleanup applies the same scope, and for named-file scopes it
  also deletes only files with the names the scan measured, at no more than
  their measured size, so it never deletes more bytes than the button
  showed. It goes by name and size, not version: a file replaced under the
  same name and no bigger is deleted (`clean.rs`, "What this does not
  bind"). Rules with
  an age limit report the newer bytes they left out; a file whose change
  time can't be read never counts as old, and a file counts as old only if
  it was also created before the limit (`rules::covers`). Whole-folder
  scopes are measured by `scanner::measure_paths`, which cleanup's tests use
  too.
* A cache too small for its own row (under 1 MB) stays counted in the app
  leftover around it, so its bytes always appear somewhere.
