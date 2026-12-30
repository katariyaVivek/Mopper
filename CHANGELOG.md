# Changelog

All notable changes to Mopper will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0] - 2026-12-30

The first release. Builds are unsigned, and what has and has not been tried on a real Windows 11 PC is listed in [`packaging/README.txt`](packaging/README.txt).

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
- **Largest files and folders**: An on-demand *Largest files & types* card (#164), an inspector for any folder with share bars and sorting (#174), search in *Largest folders*, the inspected folder and the checklist (#128, #151), and *Refresh* for one folder or one drive without scanning everything again (#197).
- **Drive map**: A map of the selected drive where bigger blocks take more space; click one to open it in the folder inspector (#246).
- **Free up space**: Say how much space you need and Mopper lists what would free it, safest first, with what each choice means (#249, #252).
- **Open on a folder**: Run `mopper.exe <path>`, or drop a folder onto `mopper.exe`, to open it in the inspector while the normal scan runs (#250).
- **See the files before you clean**: A read-only preview of the files inside a cleanup row or an app's leftovers, and a checkbox for each leftover folder (#217).
- **Copy, never write**: Copy a drive's scan, an inspected folder, a cleanup receipt or a path to the clipboard (#163, #202).
- **Errors in plain English**: What went wrong and what to do next, with the technical details folded away (#132, #206, #207, #215).
- **Keyboard and screen reader support**: Visible keyboard focus, sensible Tab order, names and roles for controls, and live announcements for screen readers (#120, #125, #203, #221, #238).
- **Stop at any time**: Scans, cleanups, leftover searches and administrator retries can each be stopped, and Mopper says what was and wasn't done (#102, #113, #216, #242).

### Security

- Never cleans while the app using the target files is running, never follows symlinks or junctions, never touches OneDrive online-only files, and never modifies file permissions or attributes.
- Preserves personal data inside app leftovers unless explicitly included, and never cleans Windows' own temporary files, Windows Update downloads, or Spotify's cache.
- Hardens Windows DLL search path on startup and authenticates both ends of the read-only *Retry as administrator* named pipe.
- The administrator helper checks every folder above the one it measures for links and holds the folder open while it reads it (#124).
- `mopper --report` leaves out findings and personal paths unless you pass `--include-paths` (#106).

[Unreleased]: https://github.com/katariyaVivek/Mopper/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/katariyaVivek/Mopper/releases/tag/v0.1.0
