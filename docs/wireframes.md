# Screen design: one screen, Water look

Canvas: https://claude.ai/artifact/WWCRvtYTXhXG916qCeExmQ (private to the owner).
It shows one screen in five states plus a "how it works" board. The layout,
colours and copy come out of the Claude vs Codex debate (`docs/debate.md`).

## Rules (owner)

- **One screen.** No sidebar, no tabs, no pages, no Back button. Rows,
  folders and Windows-managed storage open in place. The only thing that
  leaves Mopper is *Show in Explorer*.
- **Water look** (decision 16): deep navy, the selected drive drawn as a tank.

## Why the old layout failed

On the first real Windows run (1920×1080) the size column was pushed
off-screen: three drive cards in a wrapping row widened the scroll area, and
sizes were painted against its right edge. An empty 420 px inspector also
took space. The one-screen layout reserves the size column first, so this
cannot recur.

## Layout at 1180 × 760 (logical px)

| Region | Size | Shows |
|---|---|---|
| Header | 48 | Mopper, *Scan again* (a link, once nothing is being scanned or cleaned), per-drive scan status ("C: · 938,255 files · 62 s"), *Cleans only when you confirm* (*Cleans the thumbnail cache only* with decision 25 off) |
| Left column | 300 wide | Free space (28 px), "about N GB after cleaning", the tank (88 × 320) with *Largest on C:* (198 wide) beside it, legend, other drives as small tanks, then *Not counted* (Caution) naming any known folder that is on no listed drive, e.g. AppData on a `\\server\share` path |
| Checklist | 830 wide | *Drive map* (collapsible proportional treemap of the selected drive), *Free up space* (collapsible target-size planner), *Duplicate large files* (collapsible on-demand, strictly read-only duplicate finder for files over 50 MiB), *What grew* (with history), *Windows-managed storage* line, live *Filter checklist* search bar (when the drive has findings or an active query), the two fixed groups, then *Installed apps* and *History* |
| Dock | 68 | Selection and projected free space on the left; the button names the disposition: "Free ~8.6 GB now · Recycle 1.12 GB". It is enabled for what this build cleans (decisions 24 and 25): *Clean 452 MB now*, then *Cancel* · *Delete 452 MB for good* with "Can't be undone…" in Caution on the second line, then "Freed 440 MB on C:" with *Scan again* beside the button. With recycling (decision 25): *Recycle 1.2 GB* → "You can restore it from the Recycle Bin · a full Bin deletes its oldest items" → "Moved 1.2 GB to the Recycle Bin · … empty the Bin to free the rest", with *Open Recycle Bin* (decision 18) beside *Scan again* when anything was recycled (omitted on narrow windows so amounts are never cut). Parts that don't fit are dropped whole; amounts are never cut. |

Below about 1100 px wide the left column collapses into a strip above the
list (small tank, free space, drive chips, *Drive details*, which opens the
largest list and other drives in place). The *Not counted* note stays in the
strip without opening the details.

The tank was narrowed from the canvas's 104 px to 88 px in the real build so
"Program Files (x86)" fits beside it at Segoe UI 13 px.

## Parts

- **Tank.** One continuous fill = Windows' measured occupancy, shaded with a
  rounded vertical Water-to-Deep depth gradient across the hero tank, narrow
  strip tank, and drive-row thumbnails. Solid Foam line = now; dashed Shallows
  line = after the current selection, with a translucent Shallows reclaimable
  zone between them (in both wide and narrow layouts). Three labeled quarter
  ticks (25%, 50%, 75%) on the hero tank's left edge, plus a hover capacity
  tooltip. A change under 1 px is not drawn; the amount is
  printed. Level changes (including drive switches) and projection fades ease
  with cubic ease-out
  (clearing all selections fades the reclaimable zone and dashed line out
  smoothly); disclosures animate chevron rotation and clipped reveal height
  over ~180 ms; active scans, cleans, administrator retries, and uninstall
  waits show a subtle Shallows progress sweep on the tank surface and
  header/dock edge. When Windows client-area animations are off
  (`SPI_GETCLIENTAREAANIMATION`), transitions snap in one frame and active
  states show a calm static hairline. Nothing animates at idle.
- **Largest on C:** independent folder figures by file size (not
  occupancy), expanding in place one level at a time up to 3 levels deep
  (Users → profiles → subfolders; depth-3 rows are plain non-clickable
  rows without disclosure triangles). Each folder row paints a slim
  proportional Water storage bar along its bottom edge without widening the
  198 px column, and hovering a row shows a tooltip with parent share
  percentage, file count, and last-modified age (omitted when unknown or on
  non-folder rows). Expanding a folder also prints its share percentage,
  file count, and last-modified age in `folder_detail`. Root lists past 5 entries and
  subfolder lists past 6 entries end with inline *Show N more · <size>*
  / *Show fewer* links. Lower bounds show "≥" with the number of
  unreadable folders. When Windows
  refused folders outright, the list ends with a *Retry as administrator*
  link (13 px) and a 12 px Mist note: "Measures only the folders Windows
  refused. Windows asks first; Mopper changes nothing." While it measures,
  both are replaced by "Measuring as administrator…"; afterwards a note
  says what was added ("Measured 2 folders as administrator: 14.0 GB more.")
  and how many folders Windows still refused, or that permission wasn't
  given. A row Mopper never cleans with refused folders inside points there
  from its receipt. Once the drive is scanning, stopped or done, a
  single-line *Search folders…* input (with an inline *Clear* link) sits
  above the list and searches the drive's size tree in memory, matching
  folder names and relative paths case-insensitively. While it has text the
  list is replaced by a match count, a Mist note "Covers folders 1 MB or
  larger", and the largest 10 matches (name, size reserved on the right,
  relative path below when nested) with *Show N more* / *Show fewer*;
  clicking a match opens it in *Inspected folder*. The query clears when
  the drive changes or a scan restarts. Beneath the list (hidden when the
  drive is `NotScanned`, `Failed`, or `Queued`), inline *Copy summary* and
  *Copy CSV* links copy the in-memory drive tree and large root files to the
  clipboard and briefly show *Copied* for two seconds.
- **Checklist search.** When the selected drive has findings (or an active
  query), a single-line *Filter checklist* input ("Filter by name, app, or
  path…", with an inline *Clear* link and a polite live `N of M items` match
  summary) sits above *Caches & temporary files*. It filters both groups in
  memory case-insensitively across title, app, consequence, and paths without
  reordering rows (decision 12). While filtering, rows under 100 MB are shown
  directly (hiding *Show N more* / *Show fewer*), group header totals, the
  group checkbox, and group *Clear* apply only to visible matches so hidden
  rows never toggle silently, while the dock stays authoritative for the whole
  drive. If nothing matches in either group, a plain `No items match "…"` card
  with *Clear search* replaces the two groups. The query clears when switching
  drives, restarting a scan, or jumping to a hidden row via *Open details*.
- **Cards and rails:** the two cleanup groups are the raised cards (Deep,
  1 px Shoreline border, rounded, a 4 px inset stripe in the group color).
  Everything else in the checklist (*Drive map*, *Installed apps*, *What grew*,
  *Inspected folder*, prompts, history) is recessed on Abyss, turning Deep
  when a collapsible one is open. Rows with a checkbox start their text at
  50 px, all others at 16 px, and every size ends 40 px from the right edge.
- **Rows.** 40 px minimum: checkbox, title (15 px), consequence (13 px,
  never truncated: the row grows to two lines instead), size in a fixed 112 px right-aligned column,
  disclosure arrow. Checkmarks are neutral; confidence is shown by the group
  stripe and, when opened, a *Possible leftover* (or, for a cache found only by its layout, *Not verified*) label.
  A row Mopper never cleans (Windows temp, Update downloads, Spotify) has no
  checkbox; its line gives the reason. A size with unreadable folders inside
  reads "≥ 1.2 GB".
- **Opened row.** Consequence stated as observed fact plus what could happen;
  *Why Mopper thinks this* (what was measured); selectable folder paths with
  inline *Copy* (briefly *Copied*) links; kept personal data on one
  line ("Saved games kept · 80 MB"), which opens to each item with *Include
  it* / *Keep it* (decision 13; included data goes to the Recycle Bin with the
  rest) and *Show*; a receipt aligned under the size:
  Deleted for good · To the Recycle Bin · Kept · Total, and whether this
  build can clean it. After cleaning the receipt becomes *What happened*:
  Deleted (files) · Recycled (files) · Kept · Left, in use / refused /
  changed / the Bin can't take it · The scan measured · C: free space, with
  a plain note for each kind of left file and, after recycling, that the
  space comes back when the Bin is emptied plus an *Open Recycle Bin* link
  (decision 18) and an inline *Copy receipt* (briefly *Copied*) link. A cleaned row keeps its
  place (decision 12) and its line reads "Cleaned: 440 MB deleted…".
  When cleaning was refused because a program is running (`AppRunning` or
  `RunningInside`), the collapsed row names the running app ("Not cleaned:
  Google Chrome is running. Open to try again.") and the opened row's
  *Nothing was cleaned* receipt includes an inline *Try again* button
  (disabled while another clean or administrator retry is active) so the
  user can close the program and review and confirm that single row in the dock.
- **Inspected folder** (opened in place at the top of the checklist when you
  launch `mopper.exe <path>`, drop a folder onto `mopper.exe`, drop a
  folder/file onto the window, pick one with *Choose folder…* under
  *Largest on C:* or *Drive details*, or click *Inspect* on a folder row).
  Built as an information-only card on Abyss with a Shoreline border and *Close*
  link: clickable ancestor breadcrumbs, folder name + verdict badge with a
  fixed 112 px size column, consequence first, a *Why Mopper thinks this*
  evidence box on Abyss (including the inspected folder's file count and
  newest modification age when available), an inline sort toolbar (*Largest*,
  *Most files*, *Newest*, *Name A-Z*) when there are multiple child folders,
  child folders (clickable to any depth, paged with *Show all*, each painted
  with a subtle Water storage bar and muted parent share percentage, file
  count, and last-modified age alongside the fixed 112 px size column), top
  `big_files` and *Files and small folders* (with proportional share bars and
  parent percentage, omitting file count and age), and an action
  row with *Show in Explorer* alongside inline *Copy summary* and *Copy CSV*
  links (briefly *Copied*, hidden during `NeedConsent`, `Link`, `Error`, or
  preview-less `Measuring`). A *Filter subfolders…* input (with *Clear* and a match count)
  sits above the child folders once a measurement or preview with
  subfolders is shown; while it has text, the rows become every matching
  descendant folder (relative path, largest first, 12 until *Show all*),
  clicking one opens it in the card, and the file rows are hidden. The
  filter clears whenever the card opens, closes or moves to another folder.
  No checkboxes; never changes *Free now*. Links are refused without
  reading their target; folders on unscanned external or network drives show an
  inline *Measure this folder* confirmation before reading.
- **Drive map.** A collapsed recessed card at the top of the checklist (built
  like *What grew* and *Windows-managed storage*: Abyss turning Deep when open,
  1 px Shoreline border, fixed 112 px size column for scanned total with `≥`
  when folders were unreadable, animated with `Motion::disclosure` and
  `Motion::chevron`, `a11y::disclosure` header). Open, it draws a read-only
  squarified treemap (`src/treemap.rs`) from the selected drive's in-memory
  `DirNode` tree and root files with zero extra disk reads, cached by data
  revision and canvas size. Blocks are shaded with WCAG-checked Water palette
  tokens (`Water`, `Water hover`, `Shoreline`, `Current`, `Abyss`); small items
  fold into a single non-clickable *Other* block so every clickable folder
  meets the 24 px minimum target size. Sizes are never truncated inside a
  block: if a block is too small for its full size, the size is omitted inside
  the tile and shown on hover and to screen readers. Hovering or focusing any
  block shows a tooltip with folder path, formatted size, drive share
  percentage, and file count (omitted on root files and *Other*). Clicking a
  folder block or activating it with Enter/Space (2 px Shallows focus ring,
  `a11y::button`) opens it in *Inspected folder* with an instant cached
  preview; closing *Inspected folder* restores keyboard focus to the block that
  opened it. In narrow layout (`< 1100 px`), the card spans the full checklist
  width cleanly. While a drive is `NotScanned`, `Queued`, or `Failed`, the card
  stays collapsed or shows a plain status line without blocking the checklist.
- **Free up space.** A collapsed recessed card below *Drive map* (built like
  *Drive map* and *Windows-managed storage*: Abyss turning Deep when open,
  1 px Shoreline border, fixed 112 px right-aligned size column, animated with
  `Motion::disclosure`, `a11y::disclosure` header). Open, a single-line target
  input (`"e.g. 20 GB"` with inline *Clear* link and 2 px Shallows focus ring)
  and quick preset chips (`5 GB`, `10 GB`, `20 GB`) wrap cleanly in narrow
  layout (`< 1100 px`). Entering a valid size computes a deterministic,
  safest-first recovery plan (`src/planner.rs`) strictly from in-memory scan
  data on the selected drive (cached by drive data revisions and target) and
  announces the consequence-first summary and shortfall politely via
  `a11y::live_status_throttled`. Results group into three explicit tiers —
  *Safe to clean* (verified, preselectable, cleanable findings, `Delete now`
  ahead of `To Recycle Bin`), *Verified opt-in and held · read-only* (verified
  `preselect == false` and held rules with hold reasons), and *Uncertain or
  manual · read-only* (`Confidence::Possible` findings excluding kept personal
  data, measured Windows-managed storage, removable installed apps, and large
  folders with overlap deduction so no bytes are counted twice). Every row
  shows its title, safety/disposition label, wrapped consequence, unclipped
  size in the 112 px column (`≥` when unreadable), and an in-place jump link
  (*Open details*, matching Windows tool or hibernation directions, *Open
  Installed apps*, or *Inspect*). Clicking *Tick safe items* ticks only Tier 1
  safe findings in `self.checked` without reordering checklist groups or
  including kept personal data, leaving cleanup confirmation to the dock. On
  `NotScanned`, `Queued`, or `Failed` drives, the card shows a plain status
  line without blocking the checklist; malformed input shows a plain-English
  hint (`Enter a size like 20 GB or 500 MB`) and changes no selections.
- **Duplicate large files.** A collapsed recessed card below *Free up space*
  (built like *Drive map* and *Free up space*: Abyss turning Deep when open,
  1 px Shoreline border, fixed right-aligned tabular size column, animated
  with `Motion::disclosure`, `a11y::disclosure` header). Strictly read-only
  and strictly on-demand: never starts automatically on startup or drive
  switch, has zero checkboxes, zero delete/recycle buttons, never changes
  *Free now*, and never suggests which copy to remove. Unscanned removable or
  network drives ask for consent before reading (`drive_needs_consent`). While
  scanning, the card shows live stage progress with *Stop* (and stops on
  rescan, drive switch, Escape, or collapse; a stopped scan explicitly states
  it stopped before finishing and never reads as "no duplicates"). When
  finished, any unreadable or changed files/folders and skipped cloud-only
  files are counted openly, and groups of byte-for-byte identical files over
  50 MiB are sorted by extra space descending with each copy's filename, full
  path (plus keyboard-focusable/Escape-dismissible tooltip), and *Show in
  Explorer* link:

  ```text
  Collapsed:
  ┌──────────────────────────────────────────────────────────────────────┐
  │ ▸ Duplicate large files · C:                                         │
  │   Find identical files over 50 MiB on demand · read-only             │
  └──────────────────────────────────────────────────────────────────────┘

  Expanded (results):
  ┌──────────────────────────────────────────────────────────────────────┐
  │ ▾ Duplicate large files · C:                                 120 MB  │
  │   1 group · 120 MB extra · read-only                                 │
  ├──────────────────────────────────────────────────────────────────────┤
  │ 1 group of identical files over 50 MiB (120 MB extra space).         │
  │ Programs may need their own copy; Mopper does not suggest which      │
  │ copy to remove and changes nothing.                                  │
  │                                                                      │
  │ ┌──────────────────────────────────────────────────────────────────┐ │
  │ │ 2 copies · 120 MB each                              120 MB extra │ │
  │ │ clip-copy-1.mp4                                                  │ │
  │ │ C:\Videos\clip-copy-1.mp4                                        │ │
  │ │ Show in Explorer                                                 │ │
  │ │ clip-copy-2.mp4                                                  │ │
  │ │ C:\Backups\clip-copy-2.mp4                                       │ │
  │ │ Show in Explorer                                                 │ │
  │ └──────────────────────────────────────────────────────────────────┘ │
  │ Scan duplicate large files                                           │
  └──────────────────────────────────────────────────────────────────────┘
  ```
- **What grew** (decision 19; only with history on, and only when something
  on the selected drive grew by 100 MB or more since an earlier day). A
  collapsed card above Windows-managed storage, built like it: "What grew ·
  since Nov 27" (or "· since earlier scans" when the rows' dates differ),
  the first names and "· from your history on this PC" below. Open, one row
  each, biggest growth first: name (15 px), "1.0 GB on Nov 27, 7.0 GB now."
  or "Mopper cleaned it on Dec 14, leaving 0 B. 1.8 GB now." (13 px Mist),
  and "+6.0 GB" in the size column. No checkboxes; not a cleanup group.
- **Installed apps** (decision 27), a collapsed card under *App leftovers*,
  built like Windows-managed storage: "Installed apps · 42 apps" and
  "Uninstall one with its own uninstaller, then clean what it leaves
  behind"; open, the measured total in the size column. One 48 px row per
  app: name (15 px, cut with "…" at 230 px), publisher or "Microsoft Store
  app · uninstalled in Settings" (13 px Mist), the link *Uninstall* (or
  *Open Installed apps*) beside the size column, and the install folder's
  size ("≥" with unreadable folders; "measuring…" in Mist while its drive
  is still queued or scanning; "not measured" in Mist otherwise, explained
  once below the list). Hovering over a row whose name or publisher line is
  elided shows a tooltip with the full unclipped text. Directly below the
  card header, a compact inline toolbar holds a single-line search input
  ("Filter by name or publisher", with an inline *Clear* link and a
  `N of M apps` match summary when filtering) and right-aligned sort links
  (*Largest*, *Name A-Z*, *Name Z-A*, plus *Sort by size* once in-place
  size updates arrive while the card is open). When not filtering, the
  largest 12 show, then *Show all 42* / *Show fewer*; filtering shows all
  matches (or `No apps match "…"` with *Clear search*) while keeping any
  active uninstall row and its panel visible. Rows are listed when the card
  opens; as drives finish scanning or *Retry as administrator* completes,
  sizes and the header total fill in place without moving rows until you
  click *Sort by size* (decision 12). While an uninstall
  is under way the other links are Mist and say why on hover.
  Under the app's row, in place, on Abyss, 28 px in: the question (15 px
  Foam), what happens next (13 px Mist), and two 40 px buttons, filled
  *Uninstall {app}* and outlined *Cancel*; then "Starting the uninstaller
  for {app}…", "Waiting for {app} to be uninstalled." with *Stop waiting*,
  "Windows no longer lists {app}. Looking for what it left…", and "{app} is
  uninstalled. It left 390 MB in 3 folders." with one line per folder (path
  · size · what is kept), any folder kept because another app uses it, an
  install folder elsewhere with *Show in Explorer*, and *Recycle 361 MB* /
  *Keep them*. After recycling: "Moved 361 MB to the Recycle Bin." and
  each folder's result; *Open Recycle Bin* (when anything was recycled)
  beside *Close*. The app's row then reads "Uninstalled" in
  Mist, and the folders are also rows under *App leftovers*: "Left by
  {app}, which you uninstalled."
- **History**, at the foot of the list, 16 px in: a 13 px title ("History ·
  off", "History · on since Dec 5"), a 12 px Mist note and one link. Off:
  what would be kept and where, and *Turn on history*. On: what happens next
  ("Mopper compares from your next scan on another day", "Nothing here grew
  by 100 MB or more since Nov 27", or "What grew is at the top of this
  list"), the folder it's kept in, and *Forget history*.
- **Windows-managed storage.** One collapsed line (Previous Windows, Recycle
  Bin, hibernation, restore points) with measured sizes and consequences. No
  checkboxes; not counted in "Free now". Actions open the matching Windows
  tool (decision 18): Storage settings, Recycle Bin, System Protection,
  Performance Options. Hibernation has no settings page, so its link shows
  the `powercfg /h off` directions in place with an inline *Copy command*
  (briefly *Copied*) link.

## Palette (contrast checked with the WCAG formula)

| Name | Hex | Use |
|---|---|---|
| Abyss | `#07131F` | window |
| Deep | `#0C1E2E` | panels |
| Current | `#12293D` | hover, opened rows |
| Shoreline | `#1E3A52` | decorative hairlines |
| Outline | `#597C98` | tank outline, unchecked boxes, 1 px primary button rest/pressed border (3.38:1 on Current, 3.84:1 on Deep, 4.24:1 on Abyss) |
| Foam | `#EAF3FA` | primary text, checkmarks, measured level |
| Mist | `#93AEC4` | secondary text, 1 px primary button hover border (6.45:1 on Current, 7.33:1 on Deep, 8.10:1 on Abyss) |
| Water | `#0B70A4` | tank fill, primary button rest (Foam on it 4.83:1) |
| Water hover | `#096391` | primary button hover (Foam on it 5.83:1) |
| Shallows | `#8FD8FF` | projection, links, 2 px focus ring (3.47:1 on Water, 4.19:1 on Water hover) |
| Safe | `#3CCB9A` | caches group stripe |
| Caution | `#F2B453` | leftovers group stripe, *Possible leftover* |
| Danger | `#BD3C2F` | buttons for what can't be undone: *Delete … for good*, *Uninstall {app}*, *Delete history* (hover `#A63024`, pressed `#90271D`, 1 px border `#D96B5F`, hover border `#E88B7D`) |

Danger is the only red (there was none in build 1). Type: Segoe UI Variable / Segoe UI loaded from
`%SystemRoot%\Fonts` (no bundled font); 28 / 15 / 13 / 12 px.

## Findings from the first real run to fix

- Electron auto-updater folders (`%LOCALAPPDATA%\<app>-updater`) showed up as
  leftovers. Match them to their installed owner; keep pending installers.
- A bare `electron` folder in Local AppData is a developer cache, not an app.
- See `docs/debate.md` for the full fix list. Fixed in code: Cleanable
  counts only ticked items on the selected drive; badges are per finding;
  walker errors mark a folder unreadable ("≥"); the report never overwrites.
