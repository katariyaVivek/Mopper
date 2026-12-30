Mopper - portable Windows build (unsigned)

Verify this build before running
--------------------------------
Because this build is not code-signed, Windows SmartScreen may warn that it is
from an unknown publisher. Verify that mopper.exe came from this repository's
GitHub Actions release or CI workflow before choosing "More info > Run anyway":

- With GitHub CLI (checks the cryptographic signature and workflow commit):
    gh attestation verify mopper.exe -R katariyaVivek/Mopper

- With PowerShell (built into Windows; compare the SHA-256 hash against
  SHA256SUMS.txt from the release or download, or the GitHub Actions run
  summary):
    Get-FileHash .\mopper.exe -Algorithm SHA256

Opening a folder
----------------
Double-click mopper.exe to scan. To look inside one folder straight away,
drop it onto mopper.exe, or run:
    mopper.exe "C:\Users\Alex\Downloads"
This only reads. Folders on USB, network and other drives Mopper has not
scanned ask first. Not yet tried on a real PC.

What this build can delete
--------------------------
Only rows you tick, and only after you click the button at the bottom of
the window and confirm a second time. The button says how much is deleted
now and how much goes to the Recycle Bin.

- Deleted for good (the app or Windows rebuilds it; cannot be restored):
  File Explorer's thumbnail and icon cache, the legacy Internet cache, the
  DirectX, NVIDIA, AMD and Intel shader caches, Steam's shader pre-cache
  and web cache, the Firefox and Opera caches, Store apps' web caches and
  temporary state, and the caches of Chromium-based apps Mopper knows by
  name.
- Sent to the Recycle Bin (you can restore it): your temporary files older
  than 7 days, crash dumps, error reports, caches that only look like
  Chromium's, and app leftovers. The last two are never ticked for you.
  Recycling frees no space until the Bin is emptied.

Mopper never cleans while the app that uses the files is running, never
follows links, never touches OneDrive online-only files, keeps personal
data inside a leftover unless you include it, and leaves anything Windows
refuses. It touches only files that were there when it scanned and never
more bytes than the button showed. For the thumbnail cache it goes by name
and size: a file replaced after the scan by another of the same name and
no bigger is deleted. Windows' own temporary files, Windows Update
downloads and Spotify's cache are never cleaned. Everything else in Mopper
only reads, apart from the history file below once you turn it on, and an
app's own uninstaller once you ask for it (below).

History (off until you turn it on)
----------------------------------
"Turn on history", at the bottom of the list, keeps the sizes Mopper
measures in one small file on this PC:
%LOCALAPPDATA%\Mopper\history.txt. It holds sizes per cache row, per
standard folder (Downloads, Documents and so on) and per drive, never file
or folder names. A later scan on another day then says what grew ("What
grew" at the top of the list) and, after a cleaning, how much came back.
"Forget history" deletes the file and turns history off. Not yet tried on a
real PC.

Uninstalling an app
-------------------
"Installed apps", under App leftovers, lists what Windows Settings lists
with a way to uninstall it. "Uninstall" asks first; "Uninstall <app>" then
starts the app's own uninstaller, the same one Settings runs (never a
silent or forced one). Follow its steps; Windows asks for permission if it
needs it. Mopper never removes an app itself and never changes the
registry. Once Windows no longer lists the app, Mopper looks for the
folders it left in AppData, ProgramData and Program Files, keeps any that
another installed app still uses, and asks before sending the rest to the
Recycle Bin ("Recycle ..." or "Keep them"). Your own files inside, such as
saved games, stay. Store apps are uninstalled in Settings, which Mopper
opens. Tested on GitHub's runner with a test entry; not yet tried with a
real app on a real PC.

What has and has not been checked
---------------------------------
- Automated tests run on GitHub's Windows Server runner (NTFS) for every
  build: links and junctions, files in use, read-only files, files that
  appear, grow or are swapped during cleanup. The log of the run that made
  this file shows the results.
- Cleanup has NOT yet been run on a real Windows 11 PC: not the thumbnail
  cache, and none of the rest. The procedure for the thumbnail cache test
  is docs/cleanup-test-prompt.md in the repository; until such tests have
  been done and recorded, treat cleanup as untested on real PCs.
- Cleaning everything listed above is tested on the runner, including
  through its real Recycle Bin. Each rule's `cleanup` switch in
  src/rules.rs says whether it can be cleaned; DECISION_25 = false there
  returns a build to cleaning the thumbnail cache only.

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
