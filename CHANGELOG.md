# Changelog

All notable changes to Mopper will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- GitHub automatically generated release notes configuration in `.github/release.yml` mapping existing repository labels (`enhancement`, `accessibility`, `bug`, `documentation`, `github_actions`, and `rust`, with optional `feature`, `security`, and `maintenance` aliases) while excluding `dependencies` and `dependabot[bot]`.
- Root `README.md`, Keep a Changelog `CHANGELOG.md`, and maintainer labeling and pre-tag release guide in `docs/release-notes-template.md`.

### Changed

- _None yet._

### Fixed

- _None yet._

### Security

- _None yet._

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
- **Headless scan report**: `mopper --report <file>` writes scan timings and findings without overwriting existing files.
- **Build verification**: CI and release workflows publish `SHA256SUMS.txt` checksums and GitHub build provenance attestations verifiable via `gh attestation verify` and PowerShell `Get-FileHash`.

### Security

- Never cleans while the app using the target files is running, never follows symlinks or junctions, never touches OneDrive online-only files, and never modifies file permissions or attributes.
- Preserves personal data inside app leftovers unless explicitly included, and never cleans Windows' own temporary files, Windows Update downloads, or Spotify's cache.
- Hardens Windows DLL search path on startup and authenticates both ends of the read-only *Retry as administrator* named pipe.

[Unreleased]: https://github.com/katariyaVivek/Mopper/releases
[0.1.0]: https://github.com/katariyaVivek/Mopper/blob/claude/ecstatic-fermi-bfqxys/Cargo.toml
