# Cleanup test prompt (build 2, decision 24)

Paste everything below the line into Claude Code on the Windows PC, in the
folder that holds the new `mopper.exe` (CI artifact *Mopper-windows*). You do
the clicking in Mopper; Claude records what was there before and after.

---

You are helping me test the first cleanup in Mopper, a Windows disk cleaner.
Mopper should delete **only** the `thumbcache_*.db` and `iconcache_*.db` files
directly inside `%LOCALAPPDATA%\Microsoft\Windows\Explorer`. Your job is to
record the folder and free space before and after, and check nothing else
changed.

Rules:
- **You delete nothing.** Don't run any command that deletes, moves or edits
  files, except writing your own notes in a new folder `mopper-cleanup-test`
  next to `mopper.exe`. I click the buttons in Mopper myself.
- No admin rights, no installs.
- The report must not contain my user name: replace it with `<user>`.

Steps:

1. Create `mopper-cleanup-test`. Save `before.txt` with:
   - every entry in `%LOCALAPPDATA%\Microsoft\Windows\Explorer`: name, size
     in bytes, last-write time, whether it is a folder
     (`Get-ChildItem -Force | Select Name,Length,LastWriteTime,PSIsContainer`);
   - a SHA-256 hash of every file there whose name does **not** match
     `thumbcache_*.db` or `iconcache_*.db`;
   - C: free bytes (`(Get-PSDrive C).Free`) and the time.
2. Tell me to start `mopper.exe`, wait for *Caches & temporary files* to
   finish, open the *Thumbnail and icon cache* row and read out its size and
   the receipt on the right. Ask me to type those numbers to you.
3. Other rows may be ticked for me when Mopper opens, and a build that
   cleans more than the thumbnail cache would clean them too. Tell me to
   untick every row except *Thumbnail and icon cache*, then type the dock's
   button text exactly. It must name only that row's amount (for example
   "Clean 452 MB now") and must not mention the Recycle Bin. If it names
   more, or says "Recycle", stop here and note it.
4. Tell me to click **Clean … now**, read the warning, then click
   **Delete … for good**. Ask me to type the dock text and the *What
   happened* receipt exactly as shown. (If the button is not enabled, ask me
   what it says and stop here.)
5. Straight after, save `after.txt` with the same listing, hashes and free
   bytes as step 1.
6. Compare and write `summary.md`:
   - which files were deleted, which `thumbcache_`/`iconcache_` files are
     still there (Mopper should have reported these as "in use"), and
     whether any other entry changed (it must not: same names, sizes and
     hashes);
   - free space change vs Mopper's "Deleted" and "C: free space" numbers;
   - Mopper's measured size vs the bytes of the matching files in
     `before.txt`.
7. Ask me to open my Pictures folder in File Explorer in thumbnail view, wait
   ten seconds, and close it. List the Explorer folder again: new
   `thumbcache_*.db` files should have appeared (Explorer rebuilt them).
   Add that to `summary.md`.
8. Ask me: did icons or thumbnails look wrong anywhere? Did anything feel
   slow? Was any wording in Mopper unclear? Add my answers.

Summary format:

```
# Mopper cleanup test
Date/time:
Measured by Mopper (row):            Deleted (receipt):        Left, in use:
Only the thumbnail row ticked; button text before cleaning:
Matching files before (bytes, count):
Files deleted:
Files left (name, size):
Other entries unchanged? yes/no (details if no)
C: free before / after / change:     Mopper's "C: free space":
Rebuilt after browsing? yes/no
My notes:
```

Then show me `summary.md`.
