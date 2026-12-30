# Mopper

**Mopper: understand what's using your disk, and what removing it would do.**

Mopper is a single portable Windows 11 desktop executable (`mopper.exe`, written in Rust with egui) that explains what is using your disk space, shows the consequence of removing each item, and cleans only what you explicitly select and confirm. There is no installer and no background service.

## Highlights

- **Windows 11 focused**: Single portable OpenGL `.exe` (`< 10 MB`) using only DLLs already present on Windows 11.
- **Clear overview on one screen**: Scans internal drives on startup and groups findings into *Caches & temporary files* and *App leftovers*. External drives (USB, SD, Thunderbolt/USB4, network, and unidentified buses) wait until you click *Scan*.
- **Drive map**: Shows the selected drive as blocks sized by the space they take. Click one to open it in the folder inspector.
- **Free up space**: Say how much space you need (for example, 20 GB) and Mopper lists what would free it, safest first, with what each choice means. It never ticks anything uncertain.
- **Open on a folder**: Run `mopper.exe <path>`, or drop a folder onto `mopper.exe`, to open it in the read-only inspector while the normal scan runs.
- **Two-step cleanup**: Verified rebuildable caches (such as File Explorer's thumbnail/icon cache, GPU shader caches, Steam, Firefox, Opera, Store apps, and known Chromium app caches) are deleted immediately after confirmation. Temporary files older than 7 days, crash dumps, error reports, unverified caches, and app leftovers go to the Recycle Bin.
- **Installed app uninstall & leftovers**: Starts an app's own uninstaller (the same one Windows Settings runs—never quiet or forced, and never touching the registry) and then offers to recycle what the app left behind.
- **Opt-in local history**: Optionally records sizes per category, standard folder, and drive in `%LOCALAPPDATA%\Mopper\history.txt` (never file or folder names) to show *What grew* over time, with *Forget history* to remove it.
- **Read-only administrator retry**: Folders Windows won't let a standard user read are marked with `≥` and can be measured read-only via *Retry as administrator*.

## Safety guarantees

- **Only what you tick and confirm**: Nothing is deleted or recycled until you tick rows, click the action button in the dock, and confirm a second time.
- **Never cleans while an app is running**: Refuses to clean caches or leftovers while the owning program is open; Mopper never terminates apps.
- **Never follows links or touches cloud-only files**: Symlinks, junctions, and OneDrive online-only files are skipped, and file permissions or attributes are never altered.
- **Keeps personal data by default**: Saved games, documents, profiles, and other personal data inside app leftovers stay intact unless you explicitly expand and include them.
- **Protected exclusions**: Windows' own temporary files, Windows Update downloads, and Spotify's cache are never cleaned.
- **Current build status**: Builds are currently **unsigned**, and real-PC testing caveats for cleanup, history, uninstall, administrator retry, and external drives are documented in [`packaging/README.txt`](packaging/README.txt).

## Verify a build before running

Because `mopper.exe` is not code-signed yet, Windows SmartScreen may warn that it is from an unknown publisher. Verify that `mopper.exe` came from this repository's GitHub Actions release or CI workflow before choosing **More info › Run anyway**:

- **With GitHub CLI** (verifies the cryptographic build provenance attestation and workflow commit):

  ```powershell
  gh attestation verify mopper.exe -R katariyaVivek/Mopper
  ```

- **With PowerShell** (built into Windows — compare the SHA-256 hash against `SHA256SUMS.txt` from the release or download, or the GitHub Actions run summary):

  ```powershell
  Get-FileHash .\mopper.exe -Algorithm SHA256
  ```

## Documentation & change history

- **[`CHANGELOG.md`](CHANGELOG.md)** — Human-readable history of notable changes across versions.
- **[`packaging/README.txt`](packaging/README.txt)** — Detailed notes shipped alongside `mopper.exe` covering verification, what each build can delete, and what has or has not been tested on real hardware.
- **[`docs/building.md`](docs/building.md)** — Building from source, running tests, and cutting tagged releases.
- **[`docs/release-notes-template.md`](docs/release-notes-template.md)** — Pull request label taxonomy, `.github/release.yml` grouping, and pre-tag changelog checklist for maintainers.

## License

MIT — see [`LICENSE`](LICENSE).
