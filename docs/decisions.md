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
| 19 | History in later builds | **(B) Opt-in, stored only on this PC, sizes per app/category, no file names**, with "Forget history". Lets Mopper say "Zoom cache grew 6 GB since Nov 27". Not in build 1. |
| 20 | Folders Mopper can't read | **(B) Show "at least" numbers and offer "Retry as administrator"** for just the unreadable folders, read-only. Declining UAC keeps the partial view. |
| 21 | Public release | **(C) Stay private for now.** No code signing yet; builds come from CI artifacts. |
| 22 | `--report` file | **(B) Keep writing the report file, but never overwrite an existing file.** |
| 23 | Scan speed vs the PC | **(B) Adaptive.** Scan at normal priority while the PC is idle; drop to Windows background mode while you type or click (last 2 s) or while another app writes more than 20 MB/s to disk. Memory priority stays low throughout. The status line says when the scan is going slower and why. Chosen after the 2026-12-05 test: background mode made C: 3.3× slower (38 s vs 11.5 s) with no noticeable benefit on an idle PC. |
| — | Project docs | `CLAUDE.md` and `docs/` are kept up to date in the same change as the code. |

Items agreed in the Claude vs Codex debate but not yet confirmed by you are
listed at the end of `docs/debate.md`.

## What "read-only" means in build 1

Mopper never deletes, moves or writes anything on your drives. The only
actions it takes are reading folder listings, reading the installed-programs
list from the registry, and opening File Explorer or a Windows settings page
when you click it (decision 18).

The one file Mopper can write is the report you ask for with
`mopper --report <file>`, and it refuses to replace a file that already
exists (decision 22).
