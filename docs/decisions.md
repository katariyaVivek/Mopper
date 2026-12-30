# Product decisions

Decisions we made together, in the order we made them. Each one names the
question number from the planning chat so we can refer back to it.

| # | Question | Decision |
|---|----------|----------|
| 1 | Platform | **Windows 11 first.** Other platforms later. |
| 2 | Why people open Mopper | **All three jobs:** (A) free up space, (B) uninstall an app and its leftovers, (C) explain a mystery folder. |
| 3 | What "one click" means | **Checklist.** Mopper pre-selects what it recommends; you can change the selection, then click *Remove selected* once. |
| 4 | First screen | **Storage overview.** What's using space and what Mopper recommends. Click any app or folder to inspect it. |
| 5 | When scanning happens | **Starts when Mopper opens.** Findings appear as they arrive; scanning stops when Mopper closes. No background service. |
| 6 | Performance priorities | **(A) First useful result within seconds** and **(C) the PC stays responsive during a scan.** |
| 7 | What "entire PC" means | **C: first, then other internal drives automatically.** USB and network drives are opt-in. |
| 8 | Folder inspector emphasis | **Consequence first, evidence second**, with small visuals (a storage bar, not a full map). |
| 9 | Uncertain leftovers | **Shown unchecked** with the reason Mopper flagged them. |
| 10 | How space is freed | **Verified rebuildable caches are deleted immediately** after confirmation; everything else goes to the **Recycle Bin**. The button says which: "Free 2 GB now · Recycle 1 GB". |
| 11 | First cleanup checklist | **(A) rebuildable caches and temp files** and **(B) leftovers of uninstalled apps.** Developer/AI storage and large personal files come later. |
| 12 | Overview while scanning | **Two stable groups** — *Caches & temporary files* and *App leftovers* — whose totals update live. Rows inside a group never jump while you read. |
| 13 | Personal data in leftovers | **Collapsed "Personal data" row**, e.g. "80 MB of saved progress will be kept." Expand to select it deliberately. |
| 14 | First build | **A real, read-only scan** of your own drives. Cleanup buttons are visible but disabled. |
| 15 | Visual style | ~~iOS-inspired~~ — **rejected after the first real run** (sizes were cut off; the look wasn't distinctive). |
| 16 | Visual direction | **Water** (16C): deep navy, the selected drive drawn as a tank whose level drops when you clean. Palette and type in `docs/wireframes.md`. |
| 17 | Screen structure | **One screen** (owner: "Mopper is simple"). No sidebar, tabs, pages or Back button; everything opens in place. Replaces the sidebar proposal. |
| 18 | Windows tools build 1 may open | **(B) The matching Windows tool, when you click it**: Explorer, the Recycle Bin, Storage settings, System Protection, power options. Opening a tool is not a write; Mopper itself still changes nothing. |
| 19 | History in later builds | **(B) Opt-in, stored only on this PC, sizes per app/category, no file names**, with "Forget history". Lets Mopper say "Zoom cache grew 6 GB since Nov 27". Not in build 1. Built on 2026-12-14, when the owner asked for it ("build the opt in history"): see *History, as built*. |
| 20 | Folders Mopper can't read | **(B) Show "at least" numbers and offer "Retry as administrator"** for just the unreadable folders, read-only. Declining UAC keeps the partial view. Built: see *Retry as administrator, as built* below. |
| 21 | Public release | ~~**(C) Stay private for now.** No code signing yet; builds come from CI artifacts.~~ Superseded on 2026-12-18 by decision 29. |
| 22 | `--report` file | **(B) Keep writing the report file, but never overwrite an existing file.** |
| 23 | Scan speed vs the PC | **(B) Adaptive.** Scan at normal priority while the PC is idle; drop to Windows background mode while you type or click (last 2 s) or while another app writes more than 20 MB/s to disk. Memory priority stays low throughout. The status line says when the scan is going slower and why. Chosen after the 2026-12-05 test: background mode made C: 3.3× slower (38 s vs 11.5 s) with no noticeable benefit on an idle PC. |
| 24 | Build 2: first real cleanup | **(A) Fix the trust problems first, then clean one rule end to end.** Chosen 2026-12-08 after a five-model review. Fixed while still read-only: caches found only by folder layout are *unverified*, unticked and would be recycled; sizes are recorded per folder, so a leftover around a cache is never counted twice; "you stay signed in" is no longer promised as fact; leftover ownership also checks Store apps and Start menu shortcuts, and says portable apps can't be ruled out; generic folder names ("Data", "Updates"…) are never leftovers; Windows Update downloads and temp files count only files older than 7 days, and the newer bytes left out are shown. Then **the thumbnail and icon cache is the only thing build 2 deletes**: permanently, after a second click in the dock that says it can't be undone, using the exact file test the scan used, re-checked at that moment. Files File Explorer has open are left and reported. The receipt shows what was deleted, what was left, what the scan measured and how the drive's free space changed. |
| 25 | Cleaning beyond the thumbnail cache | **Clean what decisions 10 and 11 describe**: rebuilt caches deleted for good; temporary files, crash dumps, error reports, unverified caches and app leftovers sent to the Recycle Bin; each only after you tick it and confirm in the dock. Asked for on 2026-12-13 ("You have my full Permission to do everything necessary"), switched on with the owner's approval on 2026-12-14 (`rules::DECISION_25 = true`). See *Decision 25, as built* below. Not yet run on a real PC. |
| 26 | Renderer and crash report | **Ship OpenGL only; keep the crash report for now.** The owner, 2026-12-14: "Drop the wgpu if it's a good idea, keep the crash report for now." wgpu was never the default renderer and cost about 6.2 MB, so the shipped `.exe` leaves it out and meets the < 10 MB target. It stays buildable (`--features wgpu`; CI uploads it as *Mopper-windows-wgpu-experiment*) for `docs/memory-test-prompt.md`, and comes back only if that test shows it is clearly lighter. `panic = "unwind"` stays, so a cleaner that stops partway still reports what it did. |
| 27 | Uninstalling an app (job 2B) | **Start the app's own uninstaller, then offer to recycle what it left.** The owner, 2026-12-14: "build ... Uninstall an app, then clean its leftovers". Mopper starts the uninstaller Windows Settings would run (never a "quiet" or forced one), only after you click *Uninstall* and then *Uninstall {app}*; waits until Windows stops listing the app; then lists what it left, unticked, and asks before recycling it, keeping your own files. It never removes an app itself and never changes the registry (debate cut: no registry cleaning, no forced uninstall). Store apps are uninstalled in Settings, which Mopper opens. See *Uninstall, as built* below. |
| 28 | Developer & package caches | **Scan default Windows developer caches under *Caches & temporary files*, read-only until the owner enables cleanup (`rules::DECISION_28 = false`).** Adds static, cache-only catalog rules for npm, pip, Cargo, NuGet, Gradle, Yarn, pnpm, uv and Playwright while keeping their folder names in `NEVER_LEFTOVER`. While `DECISION_28` is `false`, rows stay read-only with no checkbox and explain that the measured location may differ from the tool’s configured cache. Once enabled, rows are opt-in (`preselect: false`), deleted for good as verified rebuildable caches (decision 10), and refused if a toolchain executable in `close_first` is running. See *Developer caches, as built* below. |
| 29 | Public releases | **Publish portable `mopper.exe` builds as GitHub Releases from `v*.*.*` tags.** The owner, 2026-12-18: "Mopper being private was a decision taken when everything was early stage but now I think Mopper is mature enough". `.github/workflows/release.yml` checks the tag matches `Cargo.toml`, runs the Windows test suite, enforces the < 10 MB size limit (OpenGL only, `panic = "unwind"`), runs the `--report` smoke test, writes `SHA256SUMS.txt`, attests build provenance and publishes `mopper.exe`, `SHA256SUMS.txt` and `README.txt` with generated release notes (a tag with a hyphen publishes a prerelease). Only its publish job can write; routine pushes stay on read-only `windows.yml`. Builds are still unsigned: Authenticode signing and WinGet submission need their own decision. |
| — | Project docs | `CLAUDE.md` and `docs/` are kept up to date in the same change as the code. |

The questions the Claude vs Codex debate left open (end of `docs/debate.md`)
have all been answered: decisions 18–22.

## What build 2 changes, and what it doesn't

(Build 2's scope. Decision 25, below, adds the rest.)

Build 2 deletes exactly one thing: the `thumbcache_*.db` and `iconcache_*.db`
files directly inside `%LOCALAPPDATA%\Microsoft\Windows\Explorer`, and only
after you click *Clean* and then *Delete … for good* (decision 24). Before
deleting, Mopper checks again that the folder is still that folder, that
neither it nor any folder above it (LOCALAPPDATA included) is a link, and,
on Windows, holds it open and asks Windows where it really is. It deletes
only files with the names the scan measured, still passing the same test,
and no bigger than when measured, so it never deletes more bytes than the
button showed. On
Windows each file is opened so no other program can change, rename or
delete it, checked through that open handle, and deleted through it. It
never touches subfolders, links, hard-linked files or any other file in that
folder. Files that are in use, read-only, that Windows refuses to delete, or
that appeared or grew since the scan are left and reported. What it can't
tell: a file Explorer replaced with a new one of the same name and no bigger
size is deleted; the amount stays within what was shown. If AppData was
moved to another drive through a link, Mopper refuses to clean and says so,
because it can't be sure where the files really are. (Tightened after the
2026-12-08 oversight hearing; Windows results are in CI, see
`docs/building.md`. Cleanup has not yet been run on a real PC's live
Explorer cache: `docs/cleanup-test-prompt.md`; the CI download's README says
so.)

## Decision 25, as built

On 2026-12-13, without a PC to test on, the owner wrote: "Finish, fix
whatever you can. You have my full Permission to do everything necessary …
don't make assumptions, don't fake things, just build right." CLAUDE.md asks
for an explicit decision before Mopper cleans anything beyond the thumbnail
cache, so the cleanup below was built and tested with `rules::DECISION_25`
off, and the owner approved switching it on on 2026-12-14. `cargo test`
runs every path below with the switch on, on Linux and on the Windows CI
runner (including the runner's real Recycle Bin). Setting `DECISION_25` back
to `false` returns to decision 24: only the thumbnail cache is cleaned, and
the other rows can be ticked to preview them and say "Cleaning this comes in
a later build". None of it has run on a real PC yet.

What it cleans, after you tick rows, click the button and confirm a second
time in the dock (which names what can't be undone):

**Deleted for good** (the app or Windows rebuilds it; decision 10): the
thumbnail and icon cache (as now), the legacy Internet cache, the DirectX,
NVIDIA, AMD and Intel shader caches, Steam's shader pre-cache and web cache,
the Firefox and Opera caches, Store apps' web caches and temporary state,
and the caches of Chromium-based apps Mopper knows by name.

**To the Recycle Bin** (you can restore it): your temporary files older
than 7 days, crash dumps, error reports, caches that only look like
Chromium's (unverified, never ticked for you) and app leftovers (possible,
never ticked for you).

**Never cleaned**, with no checkbox and the reason on the row: Windows' own temporary files and Windows Update downloads (only
an administrator can delete them; the row links to Storage settings, which
cleans them) and Spotify's cache (Mopper can't tell it from songs downloaded
for offline listening).

At the moment you confirm, for each row Mopper checks again:

- it comes from a rule that may be cleaned, with that rule's scope and
  disposition, and the folder is still where the rule points on this PC
  (a Chromium cache is found again the same way; a leftover is found again
  and still matches no installed program, Store app or Start menu shortcut);
- neither the folder nor any folder above it is a link (junction or
  symbolic link); on Windows it is held open so it can't be moved or
  swapped while Mopper works, and Windows confirms where it really is; each
  subfolder is held the same way while Mopper works inside it;
- the app that uses it isn't running (Steam, Firefox, Opera, a known
  Chromium app's own programs; for a leftover, any program started from
  inside it). If one is, nothing in that row is cleaned and the row names
  the program to close. Mopper never closes programs;
- only files created and last changed before the scan measured them are
  touched, and never more bytes than the button showed. A folder inside the
  temporary files that a running program was started from (an installer,
  say) is left whole.

Links are never followed or removed, cloud-only (OneDrive) files are never
touched, and anything Windows refuses (in use, read-only, permissions) is
left and reported, never forced: Mopper never changes permissions or
attributes.

Deleting for good works as it does for the thumbnail cache: each file is
opened so no other program can change, rename or delete it, checked through
that handle (a plain file with one name, still in that folder, no bigger and
no newer than measured) and deleted through it.

Recycling goes through Windows' own Recycle Bin, as File Explorer does, with
no Windows dialogs (the shell's `IFileOperation`). Before Windows removes
each item it says whether it can recycle it; when it can't (bigger than the
Bin allows, or the Bin is turned off for that drive) Mopper stops that item,
so nothing meant for the Bin is deleted for good: it is left and reported as
"the Bin can't take it". A folder goes to the Bin as one item only after
Mopper has read all of it and found nothing unreadable, no links, no
cloud-only files, nothing newer than the scan and nothing more than
measured; otherwise Mopper goes inside and does the same for each item.
What Windows reports is checked against the disk. Recycling frees no space
until the Bin is emptied, and a full Bin makes Windows delete its oldest
items to make room: the dock says both, and Mopper reads the Bin's size
again afterwards.

A leftover's personal data (saved games, profiles, documents, backups,
media you made) is kept unless you open the row and include it on purpose
(decision 13); then it goes to the Recycle Bin with the rest. A cache inside
a leftover that has its own row is left to that row.

The receipt on each row shows what was deleted, what was recycled, what was
kept, what was left and why, what the scan measured, and how the drive's
free space changed. If cleaning stops partway, it shows what Mopper logged
before it stopped and nothing more.

What it can't tell: Windows doesn't say where a program was started from
when it runs as another user or is protected, so "running from inside a
leftover" covers your own programs only. None of it has run on a real PC.

Drive consent (decision 7), as built: only internal drives are read when
Mopper opens. A "fixed" drive counts as internal only if Windows reports a
bus that sits inside the PC (SATA, ATA, SAS, SCSI, RAID, Storage Spaces, a
virtual machine's own disk and similar) or an NVMe drive it says can't be
unplugged while running. Everything else waits for *Scan*: USB, SD, MMC,
FireWire, an NVMe drive that can be unplugged (Thunderbolt and USB4
enclosures), iSCSI, Fibre Channel, a disk image (VHD), "unknown", no answer,
or a bus newer than Mopper knows. The drive Windows runs from is always
scanned. Known folders such as AppData that live on a waiting drive are not
listed, and its Recycle Bin is not measured, until you click *Scan* for it.
Before that, Mopper reads only the drive's bus type and, for local/removable
drives, its size, free space and name (Windows volume queries, no folder is
opened). Mapped network drives defer volume space and label queries too until
you click *Scan*, so an offline share never stalls startup; internal drives'
Recycle Bins are measured asynchronously on the scanner thread pool. Known folders on no
listed drive, e.g. AppData on a network path (`\\server\share`) without a
drive letter, are never read; the window says *Not counted* and names them.
*Scan again* asks again: a drive you clicked *Scan* for waits for another
click, because Mopper can't tell from its letter that it is the same drive.
None of this has been checked with real USB, Thunderbolt or FireWire
hardware yet: `mopper --report` prints each drive's bus and hot-plug answer
so it can be.

*Retry as administrator*, as built (decision 20): a folder Windows refuses
to list at all counts as nothing, and the sizes that include it are shown
as "≥". Under *Largest on C:* Mopper then offers *Retry as administrator*
("Measures only the folders Windows refused. Windows asks first; Mopper
changes nothing."). Clicking it brings up Windows' usual administrator
prompt. If you agree, Windows starts a second copy of Mopper as
administrator that lists only those folders, the same way the scan does
(links not followed, a row's age limit applied), sends back sizes and
counts but no file names, and exits. It opens nothing for writing and
writes no file. If you decline, nothing changes and the note says so.

- Which folders: those on a scanned drive that Windows refused before
  listing anything, and those inside rows Mopper never cleans (Windows'
  temporary files, Windows Update downloads). Not those inside rows Mopper
  cleans or would clean: cleaning runs without administrator rights and
  can't reach them, so those rows keep the size cleaning can touch. A
  folder Windows stopped listing partway isn't retried, because adding the
  rest would count some of it twice. Each folder is asked for once (once
  per age limit).
- Some folders belong to Windows alone (System Volume Information): an
  administrator is refused them too. They keep their "≥", and the note
  says how many folders Windows still refused.
- Not offered while a scan, a clean or a confirmation is under way, when
  Mopper already runs as administrator (nothing more could be read), or
  off Windows. *Scan again* and *Clean* wait until it has finished.
- How the two copies talk: over a named pipe that Mopper creates before it
  starts the helper, as the only copy allowed, refusing other computers, so
  no other program can stand in for either end. Mopper sends nothing until
  the program connected is the one Windows started for it. The helper
  sends nothing until the pipe belongs to the Mopper that started it (its
  process ID is on the helper's command line), and it lets Mopper identify
  but not act as it. A malformed request (wrong header, too many folders,
  an over-long or relative path) is refused. Before measuring a folder
  the helper checks that it is on a local drive and that neither it nor
  any folder above it is a junction or symbolic link, and holds it open
  while measuring so it can't be swapped; a folder that fails this stays
  marked ≥. If the helper doesn't connect within a minute, or stops
  without answering, the note says Mopper couldn't measure.
- What hasn't been checked: the Windows CI runner runs the tests as
  administrator, so the pipe, both process checks and the `runas` start
  are tested there without a prompt. The prompt itself, and a standard
  Mopper talking to a helper running as administrator, haven't been run on
  a real PC: `docs/retry-test-prompt.md` is the procedure.

Everything else is still read-only. Apart from cleaning what you confirm,
the history file once you turn history on (*History, as built*), and an
app's own uninstaller once you confirm it (*Uninstall, as built*), Mopper
only reads folder listings, reads the installed-programs and
Store-app lists from the registry, lists Start menu shortcuts, opens File
Explorer or a Windows settings page when you click it (decision 18), and,
when you click *Retry as administrator* and Windows agrees, runs the
read-only helper above. When you confirm cleaning, Mopper also lists the
running programs, to check that nothing using the files is open (not for
the thumbnail cache alone, which doesn't need it).

"Older than 7 days" (temporary files, Windows Update downloads) means
created *and* last changed more than 7 days ago: unpacking an archive keeps
its files' old change times, so an installer unpacked today is new. Links
are never counted, in rules or on the drive.

Rules for any future cleanup, agreed in the same review: execution must use
the finding's `Scope`, never just its root path; a leftover folder is never
recycled whole while it contains personal data Mopper promised to keep;
recycling frees no space until the Bin is emptied, and the receipt must say
so.

The one file Mopper can write is the report you ask for with
`mopper --report <file>`, and it refuses to replace a file that already
exists (decision 22).

## History, as built (decision 19)

Asked for on 2026-12-14 ("build the opt in history"). Off until you click
*Turn on history* at the foot of the list, which says first what would be
kept and where. That click creates the file; until then Mopper writes
nothing for history.

- **Where.** One file, `%LOCALAPPDATA%\Mopper\history.txt`, on this PC
  only. Nothing is sent anywhere. Mopper writes a new copy next to it and
  renames it over the old one, so a crash never leaves half a file; it
  never writes or reads through a link, and a file it can't read (damaged,
  from a newer Mopper, over 1 MB) is left exactly as it is. `src/history.rs`
  is the only code that writes it.
- **What.** Sizes, each with the time it was measured: each cache or
  temporary-files row from Mopper's own catalog (by the rule's name, or
  "chromium:Google Chrome" for a Chromium app Mopper knows by name), each
  scanned drive's used space ("used:C:"), and standard folders that were
  1 MB or more: your Downloads, Desktop, Documents, Pictures, Videos and
  Music, AppData Local and Roaming, ProgramData, Program Files (both) and
  the Windows folder. After a cleaning, how much a row had and how much was
  left. **No file or folder names**: app leftovers and caches Mopper only
  recognised by their layout are named after folders on your disk, so they
  are never kept. Only complete measurements are kept: a size with a folder
  Windows wouldn't let Mopper read is a lower bound, and comparing lower
  bounds would call newly readable bytes growth. When any standard folder or
  catalog finding is skipped for that reason, the History footer and expanded
  *What grew* card name the skipped built-in folder labels (never raw paths)
  and point to *Retry as administrator*; once *Retry as administrator*
  finishes, newly complete sizes are recorded and *What grew* updates in
  place. When `history.txt` can't be read or a write fails, an inline
  Caution-accented warning card appears at the top of the list with *Open
  folder*, *Try again*, and *Forget history*.
- **How long.** One entry per thing per day (scanning again the same day
  replaces it), up to 60 days of scans, nothing older than a year.
- **What it says.** When a scan finishes, each size is compared with the
  same measurement on an earlier day: the earliest kept, or, if Mopper
  cleaned it since, what was left after that cleaning. Only like is
  compared with like: a rule whose definition changed in a newer Mopper, a
  drive whose capacity changed, a folder now on another drive, or a
  personal folder Windows keeps outside your user folder (Known Folders,
  e.g. Documents moved to OneDrive) starts afresh. *What grew* at the top of the list (collapsed, information only,
  no checkboxes, decision 12) lists what grew by 100 MB or more on the
  selected drive, biggest first, worked out once when the scan finished:
  "Your Downloads folder · 2.1 GB on Nov 27, 14.0 GB now · +11.9 GB". An
  opened row says the same in its evidence ("On Nov 27 this was 1.0 GB: it
  grew 6.0 GB since", or "Mopper cleaned this on Dec 14, from 2.0 GB down
  to 0 B. This scan measured 1.8 GB.").
- **Forget history** deletes the file (and Mopper's folder if nothing else
  is in it), and history is off.
- What hasn't been checked: dates use this PC's time zone
  (`SystemTimeToTzSpecificLocalTime`), tested only on CI's Windows runner;
  nothing of history has run on a real PC yet.

## Uninstall, as built (decision 27)

Asked for on 2026-12-14 ("build the opt in history and Uninstall an app,
then clean its leftovers"). The debate's plan (hand off to Windows, rescan
the app's known paths afterward, keep shared publisher folders under
review) with one change the owner asked for: Mopper starts the uninstaller
itself instead of only opening Settings, so it knows which app went and
when.

- **Where.** *Installed apps*, a card under *App leftovers* (closed until
  you open it; one screen, decision 17). It lists what Settings › Apps lists
  with a way to uninstall it: not system components, updates, or entries
  marked *NoRemove*. Each row has its install folder's size when the drive
  walk measured it ("measuring…" while its drive is queued or scanning,
  "not measured" otherwise, said why below the list), largest first, listed
  once when you open the card so rows never move on their own (decision 12).
  When a drive finishes scanning or *Retry as administrator* completes while
  the card is open, Mopper backfills each row's size and the header total in
  place without re-sorting, and offers a *Sort by size* link to re-order
  largest-first on demand. Hovering over any row whose app name or publisher
  is clipped shows the full text in a tooltip. The largest 12 show; *Show
  all* shows the rest. A compact toolbar at the top of the opened card lets
  you filter by name or publisher (bypassing the 12-row limit while
  searching) and re-sort explicitly by *Largest*, *Name A-Z*, or *Name Z-A*;
  an active uninstall stays visible regardless of filter or sort, and both
  reset when the card closes or on *Scan again*.
- **Asking.** *Uninstall* opens a panel under that row and brings it into
  view (at the top of the card only while the row isn't listed: card closed,
  or filtered out): "Mopper starts the
  uninstaller that came with {app}, the same one Windows Settings runs.
  Follow its steps; it decides what to remove." and that Mopper then looks
  for what it left and asks before cleaning any of it. Nothing starts until
  you click *Uninstall {app}*. Store apps say "Microsoft Store app ·
  uninstalled in Settings" and their button opens Settings › Installed apps
  (decision 18).
- **Starting.** The command is read from the app's entry at that moment:
  `msiexec.exe /x {product code}` for a Windows Installer product (from
  System32, never found through PATH), else its *UninstallString*, with
  `%variables%` expanded. Never *QuietUninstallString*: the uninstaller
  shows its own steps and questions. Windows starts it over Mopper's window
  and asks for permission itself when the uninstaller needs it; Mopper
  never asks to run as administrator. An unquoted path with spaces runs the
  `.exe` it names that exists; unlike Windows, it never runs a different
  program (a stray `C:\Program.exe`). Saying no to Windows' prompt changes
  nothing and says so; a missing uninstaller says it isn't there any more.
- **Waiting.** Mopper asks Windows for the uninstaller's process handle
  (`SEE_MASK_NOCLOSEPROCESS`) and checks once a second both whether Windows
  still lists the app (its registry entry) and whether that process has
  exited (non-blocking). Only "the entry is gone" counts; an entry Mopper
  can't read counts as still there. When the entry disappears, it must stay
  gone for 3 seconds (an installer that rolls back lists the app again; an
  uninstaller removes its entry near its end). When the started process
  closes while Windows still lists the app for 3 seconds (cancelled,
  repaired, failed, or a stub uninstaller that handed off to another
  window), Mopper leaves the blocking wait state, re-enables *Scan again*
  and other *Uninstall* links, and shows a note with *Check again* and
  *Close*. Many uninstallers (NSIS ones, for example) copy themselves
  elsewhere and close the first process at once, so while that note is open
  Mopper goes on checking every second and looks for leftovers by itself
  once Windows no longer lists the app; if a scan or cleanup is running
  then, it waits for that to finish first. If Windows didn't return a process handle or the
  uninstaller stays open past 2 minutes, Mopper keeps polling with *Stop
  waiting* available and shows a reminder. *Stop waiting* ends the wait and
  says Scan again finds what it left later. Scan again isn't offered while
  an uninstall is under way.
- **Looking.** Then, off the window's thread, Mopper reads the installed
  apps again and looks for the folders that belonged to the app in the
  places leftovers are looked for (AppData Local and Roaming, the per-user
  Programs folder, ProgramData, both Program Files), on drives it may read
  (decision 7):
  by the install folder Windows gave for it, or by the folder's name
  matching the app or its publisher, exactly as a scan matches leftovers.
  A folder another installed app still matches (a publisher folder two apps
  share) is kept, and the panel says which app uses it; so is one a Start
  menu shortcut left with the app's name still matches, and the panel says
  that shortcut is still there. An install folder
  outside those places (another drive, say) is shown with *Show in
  Explorer*, never cleaned. Caches already listed under *Caches & temporary
  files* stay with their own row; what a leftover holds besides them is its
  size, as in a scan.
- **Offering.** Under the row: "{app} is uninstalled. It left 390 MB in 3
  folders.", each folder with its size and the personal data kept in it,
  and *Recycle 361 MB* / *Keep them*. The same folders are added to *App
  leftovers*, unticked (decision 9), as "Left by {app}, which you
  uninstalled.", with the reason as the first line of their evidence.
  *Recycle* cleans exactly those folders with `clean.rs`, as the dock
  would for a leftover: to the Recycle Bin, your own files kept unless you
  include them in the row (decision 13), nothing else that is ticked. The
  panel and the dock then say what went and what stayed.
- What hasn't been checked: CI's Windows runner starts a real uninstaller
  (a test entry whose uninstaller removes itself), sees its process handle
  report exit and Windows stop listing it, and checks the MSI command and
  *NoRemove*. No real app has been uninstalled through Mopper on a real PC
  yet, nor a Windows Installer product, nor an uninstaller that asks for
  permission.

## Developer caches, as built (decision 28)

Decision 11 deferred developer and AI storage from the first cleanup checklist,
and `leftovers::NEVER_LEFTOVER` hides package-manager folders so they never
show up as uninstalled-app leftovers. As a result, multi-gigabyte developer
caches were invisible in Mopper's checklist.

- **What is scanned.** Nine static catalog rules in `src/rules.rs`, listed
  under the existing *Caches & temporary files* group (decision 12):
  npm (`%LOCALAPPDATA%\npm-cache`, `%APPDATA%\npm-cache`),
  pip (`%LOCALAPPDATA%\pip\Cache`),
  Cargo (`%USERPROFILE%\.cargo\registry\cache`, `%USERPROFILE%\.cargo\registry\src`, `%USERPROFILE%\.cargo\git\checkouts`),
  NuGet (`%USERPROFILE%\.nuget\packages`, `%LOCALAPPDATA%\NuGet\v3-cache`),
  Gradle (`%USERPROFILE%\.gradle\caches`),
  Yarn (`%LOCALAPPDATA%\Yarn\Cache`),
  pnpm (`%LOCALAPPDATA%\pnpm-cache`),
  uv (`%LOCALAPPDATA%\uv\cache`), and
  Playwright (`%LOCALAPPDATA%\ms-playwright`).
  Every rule is scoped strictly to rebuildable cache subdirectories so
  credentials, configuration files and installed binaries (such as
  `%USERPROFILE%\.cargo\bin` or `%USERPROFILE%\.gradle\gradle.properties`)
  are never scanned or touched. Relocated caches (custom `CARGO_HOME`,
  `NUGET_PACKAGES`, etc.), WSL and Docker virtual disks remain out of scope.
- **Read-only by default.** Cleanup is gated behind `rules::DECISION_28`,
  which ships as `false` until the owner explicitly approves destructive
  cleanup (CLAUDE.md; decision 11). While `false`, each row has no checkbox,
  `Finding::cleanable()` is `false`, `clean::clean_logged` refuses with
  `Refused::NotCleanable`, and the row's `hold` message advises checking the
  tool’s configured paths before clearing anything.
- **Once enabled (`DECISION_28 = true`).** Every developer cache rule stays
  opt-in (`preselect: false`), uses `Action::DeleteNow` (`rebuilt: true`,
  decision 10), verifies paths through `rules::expand`, `chain(p)` (refusing
  symlinks/junctions) and `rules::covers`, and refuses cleanup while a
  toolchain executable in `close_first` (`node.exe`, `python.exe`, `cargo.exe`,
  `rustc.exe`, `dotnet.exe`, `msbuild.exe`, `java.exe`, `uv.exe`) is running.

## Duplicate large files, as built (decision 29)

*Duplicate large files* is the first feature in Mopper that reads what is
inside files. It does so only when the user explicitly clicks to scan the
selected drive (and after drive consent on unscanned removable or network
drives), strictly read-only, without opening cloud-only placeholders or
following links, and it keeps and sends nothing: file contents are compared
in memory with reusable buffers and discarded immediately, nothing is written
to disk or history, and no delete or recycle action is offered.

