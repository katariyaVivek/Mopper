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
| 15 | Visual style | ~~iOS-inspired~~ — **rejected after the first real run** (sizes were cut off; the look wasn't distinctive). Next: wireframes first, then pick a unique visual direction. |
| 17 | Screen structure | Proposed in the wireframe canvas (`docs/wireframes.md`): sidebar (Overview · Clean up · Explore), detail panel opened on demand, fixed size column, docked action bar. **Awaiting your review.** |
| 16 | Project docs | `CLAUDE.md` and `docs/` are kept up to date in the same change as the code. |

## What "read-only" means in build 1

Mopper never deletes, moves or writes anything on your drives. The only
actions it takes are reading folder listings, reading the installed-programs
list from the registry, and opening File Explorer when you ask it to.
