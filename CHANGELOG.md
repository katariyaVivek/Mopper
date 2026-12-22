# Changelog

All notable changes to Mopper will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- GitHub automatically generated release notes configuration in `.github/release.yml` mapping existing repository labels (`enhancement`, `accessibility`, `bug`, `documentation`, `github_actions`, and `rust`, with optional `feature`, `security`, and `maintenance` aliases) while excluding `dependencies` and `dependabot[bot]`.
- Root `README.md`, Keep a Changelog `CHANGELOG.md`, and maintainer labeling and pre-tag release guide in `docs/release-notes-template.md`.
- Live in-memory search for *Largest folders*, *Inspected folder*, and the cleanup checklist (#128, #151).
- Per-group *Clear* links and dock selection reset controls (#122).
- Per-job leftover scan cancellation with a *Stop looking* link (#113).
- Release workflow fail-fast gates verifying embedded Windows PE `VersionInfo` metadata, `--version` CLI output, and a dated `CHANGELOG.md` heading on stable tags (#137).
- On-demand *Largest files* and file-type scan card (#164).
- Read-only clipboard copy for drive scans, inspected folders, and cleanup receipts (#163).
- WinGet publishing workflow (`.github/workflows/winget.yml`) with portable manifest templates in `packaging/winget/`; it skips with a notice until the owner sets up publishing (#123).

### Changed

- Accessibility upgrades across the UI: AccessKit heading levels and dashboard landmarks (#120), tooltip trigger names, descriptions, and focus rings (#125), drive search row button metadata (#141), higher-contrast installed-apps search with focus ring, label, and live status (#149), contextual accessible link labels (#150), and restoring search input focus when clear links activate (#159).
- UI polish and keyboard navigation: darkened hover state and 1px boundary stroke on primary filled buttons (#119), unified scroll animation policy with local progress sweeps (#152), keeping boundary and focused checklist rows mounted during viewport culling (#142), and bounded receipt labels, scrollbar inset, and two-tone titles without ever cutting the drive row's free-space size (#160).
- Startup, scan, and UI performance: deferred network drive volume queries until opt-in and asynchronous Recycle Bin sizing (#107), overlapped and parallelized installed-app discovery after fast cache rules (#127, #157), viewport culling and cached previews/summaries across apps, checklist, folder, and search lists (#114, #136, #147, #153, #161), background-threaded inspected-folder and personal-folder checks (#117, #130), and bounded, deduplicated leftover and directory walks (#115, #139, #140, #143).
- CI workflow updates in `.github/workflows/windows.yml`: added `pull_request` triggers, concurrency cancellation, and fork-PR attestation guards, and restricted push triggers to default branches (#138, #158).

### Fixed

- Clear and deduplicate drive findings on per-drive rescans (#154), isolate per-drive scan events from initial pass state with busy guards (#118), and tag cleanup receipts by cleaned drive so they persist across drive switches (#156).
- Show an unreadable-folder message instead of an empty folder in the inspector when a directory cannot be listed (#133).
- Trap and restore keyboard focus in the close guard modal (#112).
- Replace history failure flags with a typed recovery state so history load and save failures recover cleanly (#111).
- Handle already-removed apps gracefully during uninstall (#148).
- Filter non-removable Microsoft Store packages before indirect lookup and resolve indirect display names accurately (#121, #135).

### Security

- Default headless `mopper --report <file>` output omits individual findings, finding paths, kept personal-data paths, and raw unlisted UNC/network paths so reports can be shared safely; pass `--include-paths` to opt in to full local paths with a privacy warning banner (#106).

## [0.1.0] - Unreleased

Baseline capabilities for crate version `0.1.0` (`Cargo.toml`, MIT license, Rust 1.95+):

### Added

- **Single portable Windows 11 executable**: Rust + egui desktop app (`mopper.exe`, OpenGL renderer, `< 10 MB`, no installer, no background service) with embedded Windows PE version metadata, application icon, and `--version` / `-V` flag.
- **Live storage overview**: Scans the Windows system drive and internal drives on startup with adaptive I/O priority, while keeping USB, SD, Thunderbolt/USB4, network, and unidentified drives opt-in until you click *Scan*.
- **Consequence-first cleanup with two-step confirmation**:
  - Deletes verified rebuildable caches immediately after confirmation (File Explorer thumbnail and icon cache, legacy Internet cache, DirectX/NVIDIA/AMD/Intel shader caches, Steam shader pre-cache and web cache, Firefox and Opera caches, Microsoft Store app web caches and temporary state, and known Chromium-based app caches).
  - Sends temporary files older than 7 days, crash dumps, error reports, unverified Chromium-like caches, and uninstalled-app leftovers to the Recycle Bin.
- **Read-only *Retry as administrator***: Measures unreadable folders (shown with `≥`) via an isolated, read-only elevated helper over a verified named pipe without modifying files.
- **Opt-in local growth history**: Stores only category, standard-folder, and drive sizes (never file or folder names) in `%LOCALAPPDATA%\Mopper\history.txt` to report *What grew* across scans, with *Forget history* to remove it.
- **Installed apps uninstall and leftover cleanup**: Lists installed apps, launches each app's own uninstaller (never quiet or forced, never edits the registry), and offers to recycle remaining leftover folders while keeping personal data by default.
- **Read-only developer & package cache visibility**: Measures default caches for npm, pip, Cargo, NuGet, Gradle, Yarn, pnpm, uv, and Playwright under *Caches & temporary files* without modifying them.
- **Headless scan report**: `mopper --report <file>` writes scan timings, counts, and per-group totals without overwriting existing files, omitting individual findings and personal paths by default; pass `--include-paths` to opt in to full local paths with a privacy warning banner.
- **Build verification**: CI and release workflows publish `SHA256SUMS.txt` checksums and GitHub build provenance attestations verifiable via `gh attestation verify` and PowerShell `Get-FileHash`.

### Security

- Never cleans while the app using the target files is running, never follows symlinks or junctions, never touches OneDrive online-only files, and never modifies file permissions or attributes.
- Preserves personal data inside app leftovers unless explicitly included, and never cleans Windows' own temporary files, Windows Update downloads, or Spotify's cache.
- Hardens Windows DLL search path on startup and authenticates both ends of the read-only *Retry as administrator* named pipe.

[Unreleased]: https://github.com/katariyaVivek/Mopper/releases
[0.1.0]: https://github.com/katariyaVivek/Mopper/blob/claude/ecstatic-fermi-bfqxys/Cargo.toml
