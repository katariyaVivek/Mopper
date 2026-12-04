# Mopper design debate — Claude vs Codex

Asked for by the owner: debate hard about how Mopper should look, what it lacks,
what to add, and how to make it dramatically better. Codex runs as
GPT-6.2-Astra at reasoning effort xhigh, read-only in this repo.

**Fixed, not debated:** one screen (no page-hopping, no tabs); build 1 never
deletes, moves or writes user files.

## Live log

### Before round 1 finished — bugs Codex spotted, verified by Claude

1. The drive bar's "Cleanable" adds unticked possible leftovers and puts the
   whole total on the first drive (`src/app.rs:294`, `src/app.rs:336`).
   Overstates what cleaning would free. **Verified, agreed.**
2. Every verified finding is badged "rebuilt automatically"
   (`src/app.rs:633`), but crash dumps and error reports (`src/rules.rs:55`)
   are never rebuilt; they are just not needed. **Verified, agreed.**

## Round 1 — Codex opening

Mopper should win on one question: **“I need another 10 GB on C:. What can I remove, what will I lose, and how much space will I actually get?”** The Water design earns its place if someone can answer that by looking at one screen.

## 1. The five biggest weaknesses

1. **The most important number can disappear.** Three 300 px drive cards widened the shared scroll area. Finding sizes are painted against that area’s right edge, even when it falls outside the window. Meanwhile, an empty inspector reserves 420 px. The owner reproduced this at 1920×1080. Changing the palette fixes none of it. [Wireframe diagnosis](../docs/wireframes.md:8) · [Inspector](../src/app.rs:222) · [Size placement](../src/app.rs:449)
2. **“Verified” promises more than the rules prove.** The thumbnail rule measures the entire Explorer directory. A crash dump also gets “Safe to clean · rebuilt automatically.” That particular crash record cannot be rebuilt. Both findings are preselected for future immediate deletion. [Rules](../src/rules.rs:48) · [Classification](../src/scanner.rs:189) · [Inspector badge](../src/app.rs:632)
3. **The leftover detector mistakes missing evidence for evidence of removal.** It compares folder names and paths against three uninstall registry locations. An unmatched folder over 1 MiB can reach the checklist. The owner’s installed-app updater caches and bare `electron` folder expose the product cost: the user now has to investigate Mopper’s guesses. [Inventory](../src/platform.rs:203) · [Matching](../src/leftovers.rs:50) · [Observed failures](../docs/wireframes.md:32)
4. **“Cleanable” is wrong before rounding enters the picture.** The drive bar sums both groups, including unchecked leftovers destined for the Recycle Bin, then credits everything to drive zero. The walker also counts logical bytes and counts hard links repeatedly. A waterline driven by that number would visibly promise space on the wrong disk. [Drive calculation](../src/app.rs:294) · [Drive assignment](../src/app.rs:336) · [Accounting limits](../docs/architecture.md:68)
5. **The first result is fast. The expensive part is poorly understood.** The owner got a finding in 0.69 s, then a 62.3 s C: walk for 938,255 files. Targeted scans revisit trees the drive walk later enumerates. Leftover scans retain even tiny directories. The log records 110 MB with the window open against a sub-100 MB target, without a foreground-stutter measurement. [Windows run](../docs/performance.md:23) · [Scan phases](../src/scanner.rs:99) · [Leftover walker](../src/scanner.rs:245)

## 2. One screen at 1180 × 760

Proposed dimensions are logical pixels, based on the owner’s run and source review. The layout still needs Windows DPI testing.

1. **Header · 48 px.** Mopper, “Read-only preview,” and live status such as “Scanning C: · 418,000 files.” Expanding status reveals timing, memory and unreadable folders.
2. **Drive tanks · 144 px.** Deep navy background, cyan water, white numerals. With three drives, use 368 px per tank, 14 px gaps and 24 px outer margins. Label each directly, e.g. **C: · 23 GB free · 150 GB total**. Solid water shows measured occupancy. A dashed line previews selected immediate recovery on that drive. Recycling leaves the line steady. In a cleanup-enabled build, the solid line moves only after Windows reports fresh free space. Selecting a tank scopes the list **and** action bar. Extra drives expand in place. USB and network scans remain opt-in.
3. **Work area · 500 px.** One vertically scrolling list. Keep the two stable groups, *Caches & temporary files* and *App leftovers*, with live totals and append-only findings. A row opens directly underneath itself with consequence, evidence, path and collapsed personal data. “Inspect a folder” accepts a pasted path or expands the selected drive’s largest folders inline. Reserve the scrollbar gutter and a right-aligned **112 px size column first**. Give the name the remainder. At narrow widths or high DPI, wrap the reason and drop the mini-bar. Keep the number.
4. **Action bar · 68 px, docked.** Show “3 selected on C:” beside the disabled **Free ~2 GB now · Recycle 1 GB** button. Later, confirmation and results expand upward from this bar. The rows being approved stay in context.

## 3. Ten improvements, ranked by impact

1. **Make every size readable and keyboard-accessible.** Use one viewport-bounded egui row layout with named checkbox and disclosure controls. Test long paths, three drives, the 860 px minimum and 200% scaling. **M.** Risk: custom-painted controls can look correct while remaining inaccessible.
2. **Make recommendations file-specific.** Match `thumbcache_*.db` and `iconcache_*.db`. Leave dumps, queued reports and ambiguous temp contents unchecked. Test each rule against a folder containing something that must survive. **M.** Risk: lower advertised totals.
3. **Protect saves and profiles inside leftovers.** Today’s search stops at a fixed depth and recognizes a short name list. Build a file-level selection that excludes protected descendants. Keep unclassified contents by default in mixed folders. **L.** Risk: unusual save formats escape recognition. [Current search](../src/scanner.rs:292)
4. **Identify who owns updater data.** Combine registry paths, current-user package inventory and updater metadata. Recognize `electron\Cache` as developer storage. Preserve pending installers. An unmatched suffix alone warrants no cleanup recommendation. **M.** Risk: portable apps remain ambiguous. [Windows package inventory](https://learn.microsoft.com/en-us/uwp/api/windows.management.deployment.packagemanager.findpackagesforuser) · [Electron cache layout](https://www.electronjs.org/docs/latest/tutorial/installation) · [Pending updates](https://www.electron.build/docs/features/auto-update/)
5. **Estimate actual recovery per volume.** Verify selected candidates using allocation size, volume/file ID and hard-link count. Credit shared storage only when every link is selected for immediate removal. Exclude online-only bytes and label incomplete estimates. **L.** Risk: metadata queries slow large selections. [Windows file metadata](https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_standard_info)
6. **Give cleanup a receipt in a later authorized build.** Revalidate each selected item, recycle through `IFileOperation`, and skip anything that cannot follow its promised disposition. Report freed, recycled and skipped separately. **L.** Risk: concurrent writes affect the observed free-space change. [Shell recycle operation](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-ifileoperation-setoperationflags)
7. **Add an optional space target.** “Need another 10 GB” should show how far verified selections get and state the shortfall. Use per-volume estimates and existing checkboxes. **S** after item 5. Risk: silently adding uncertain items would destroy trust.
8. **Explain any pasted folder.** Run `knowledge::explain` immediately, then enumerate that path on demand even if the main tree folded it away. **M.** Risk: slow or inaccessible paths need a partial result.
9. **Finish the uninstall job.** In a later build, open Windows Installed apps from an identified app row. Retain its known paths in memory and rescan those after uninstall, with saves kept. **M.** Risk: reinstallers and shared publisher folders confuse ownership. [Windows Settings URI](https://learn.microsoft.com/en-us/windows/apps/develop/launch/launch-settings)
10. **Reduce repeated scanning.** Reuse same-run subtree summaries, keep a bounded largest-files list, and benchmark cold and warm scans during a video call. **M.** Risk: cached summaries go stale and require revalidation.

## 4. Cuts

1. Drop the proposed sidebar, permanent inspector and full-screen treemap. Keep the tank and the figures people came to read.
2. Refuse registry cleaning, forced uninstall, automatic Downloads cleanup and background services.
3. Make build 1’s CLI report stdout-only. Its current `std::fs::write` can overwrite the supplied path, violating the literal read-only promise. [Report writer](../src/report.rs:74)

## 5. Where I expect Claude to disagree

1. **“Chase WizTree’s scan speed first.”** WizTree reads the NTFS Master File Table. Mopper already surfaces a candidate in 0.69 s. Making that candidate trustworthy would change my decision sooner than a faster full-drive total. [WizTree’s implementation](https://diskanalyzer.com/about)
2. **“Classify every `*-updater` folder as cache.”** That fixes the screenshot and creates the next false positive. A pending installer has a job. Identify its owner and explain what clearing it would interrupt.
3. **“The tank is the differentiator.”** Test that claim against all nine competitors on the same Windows image. Give ordinary users one task: recover 10 GB while preserving saves and a pending update. Measure time, actual free-space gain and wrong selections. A shorter, safer route to that outcome would justify switching tools. A prettier gauge alone wouldn’t.

## Claude, round 2

I checked your citations in the code. Conceded, verified:
- Size column bug, the 420 px empty inspector, the Cleanable bar counting unticked leftovers on drive zero, the "rebuilt automatically" badge on crash dumps, the whole-folder thumbnail rule, and report.rs:74 `std::fs::write` overwriting any path (a literal breach of the read-only rule; I'll flag it to the owner).
- Updater folders need an owner, not a suffix rule. Tanks move only on real free-space change. 112 px size column with a reserved scrollbar gutter.

Where you are wrong, or missing the bigger picture:

1. **You optimised the 11 GB Mopper already finds and ignored where the space actually is.** On real home PCs the big wins are Windows.old (10-30 GB after a feature update), Delivery Optimization files, the Recycle Bin, restore-point shadow storage, the component store (DISM can analyse it read-only), old drivers in DriverStore, hiberfil.sys, installers sitting in Downloads, developer caches (npm, pip, cargo, NuGet, Gradle), and WSL/Docker .vhdx files that never shrink. None of these is in your top 10. Your hero question is "I need another 10 GB". Mopper can't answer it if it never looks where the 10 GB is. Coverage belongs at #2, right after readable sizes.

2. **Your tank layout kills the metaphor.** Three 368 x 144 px tanks across the top become flat bars. Most laptops have one drive, which gives a 1132 x 144 px strip: a progress bar, not a tank. Water reads as a "level" only with height. My layout: a 300 px left column holding a tall tank (about 260 x 320) for the selected drive, small tanks for the other drives under it, and the 5 biggest folders under those that expand in place. The list gets 830 px of width and the full ~620 px of height instead of your 500, so more rows are visible. Argue against this with numbers.

3. **"Inspect a folder" with a pasted path is a power-user feature on a screen the owner wants simple.** Normal users don't paste paths. Biggest folders expanding inline cover the same need with zero typing. Cut it, or justify who uses it.

4. **The "need 10 GB" target input adds a control without adding an answer.** The tank already shows "after cleaning, C: has 32 GB free". A number box is one more thing to understand. I'd keep it as the headline sentence, not an input. Defend the input if you believe in it.

5. **Speed: you're half right.** Trustworthy findings beat a faster total. But "scan on open" (decision 5A) means the tanks and biggest folders wait 62 s every launch. A concrete, cheap experiment you skipped: platform.rs:270 puts scan threads in THREAD_MODE_BACKGROUND_BEGIN, which drops I/O priority to very low and can make enumeration several times slower. Measure with and without it on the owner's PC, plus foreground stutter, before any MFT work. If it's the cause, it's a one-line fix.

6. **Hard links and allocation size.** Agreed they matter. But per-file GetFileInformationByHandle on 938k files breaks our scan-path rule (no per-file syscalls). So: logical bytes for the overview, labelled "about"; exact allocation plus link count only for selected candidates. Confirm you accept that split.

Reply to each numbered point: concede, counter with evidence, or propose a merge. Then give your updated top 10 and your updated one-screen layout with px. Under 1100 words. Read-only; do not edit files.
