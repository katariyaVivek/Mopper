Mopper - test build from CI (unsigned, not a release)

What this build can delete
--------------------------
One thing only: File Explorer's thumbnail and icon cache files
(thumbcache_*.db and iconcache_*.db directly inside
%LOCALAPPDATA%\Microsoft\Windows\Explorer). It does that only after you
click Clean and then "Delete ... for good". Deleted files do not go to the
Recycle Bin and cannot be restored; Explorer rebuilds them as it needs them.
It deletes only files with the names the scan measured and never more bytes
than the button showed, but it goes by name and size: if a file was
replaced after the scan by another of the same name and no bigger, that
file is deleted. Everything else in Mopper only reads.

What has and has not been checked
---------------------------------
- Automated tests run on GitHub's Windows Server runner (NTFS) for every
  build: links and junctions, files in use, read-only files, files that
  appear, grow or are swapped during cleanup. The log of the run that made
  this file shows the results.
- Cleanup has NOT yet been run against a real, live Explorer cache on a
  real Windows 11 PC. The procedure for that test is
  docs/cleanup-test-prompt.md in the repository; until it has been done and
  recorded, treat cleanup as untested on real PCs.
- The switch that enables it is `cleanup: true` on the "Thumbnail and icon
  cache" rule in src/rules.rs.
- Cleaning other caches, temporary files, crash dumps, error reports and
  app leftovers (some deleted, most sent to the Recycle Bin) is built and
  tested, including through the runner's real Recycle Bin, but switched OFF
  in this build (DECISION_25 = false in src/rules.rs) until the owner
  decides. In this build those rows can be ticked to preview them only.

Folders Windows won't let Mopper read
-------------------------------------
Sizes that include such folders are marked as "at least" (the window shows
a >= sign). Under the largest folders, "Retry as administrator" measures
just those folders: Windows asks first, then a second copy of Mopper
running as administrator only lists them and reports their sizes. It
deletes and writes nothing. On the CI runner this has been tested without
the prompt (the tests run as administrator there); the prompt itself has
not yet been tried on a real PC. The procedure is
docs/retry-test-prompt.md in the repository.

Drives
------
Mopper scans the drive Windows runs from and other internal drives when it
opens. USB drives, SD cards, network drives, Thunderbolt or USB4 drives and
drives it can't identify are only listed (name, size, free space, and the
bus Windows reports) until you click Scan for them. A folder such as
AppData that is on no listed drive (a network share without a drive
letter) is never read; the window lists it under "Not counted". How real
USB, Thunderbolt and FireWire drives are sorted has not yet been checked on
real hardware: "mopper --report out.txt" prints each drive's bus and
whether it waits for Scan.
