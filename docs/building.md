# Building, testing and running

## Requirements

- Rust 1.95 or newer (enforced by `rust-version = "1.95"` in `Cargo.toml`).
- The repository root includes `rust-toolchain.toml`, which pins the exact toolchain channel (`1.100.1`, `profile = "minimal"`, with `rustfmt` and `clippy`). When you use `rustup`, it reads `rust-toolchain.toml` automatically so local builds match CI.
- To build the Windows `.exe` from Linux: the `x86_64-pc-windows-gnu` target and MinGW-w64.

```bash
rustup target add x86_64-pc-windows-gnu
```

```bash
sudo apt-get install -y gcc-mingw-w64-x86-64
```

### Upgrading the Rust toolchain

Toolchain bumps are kept explicit in `rust-toolchain.toml` rather than automated by Dependabot so upstream Rust releases do not unexpectedly shift compiler behavior or invalidate the CI `Swatinem/rust-cache` entry. Both `rustup` and the Windows CI/release workflows (`.github/workflows/windows.yml`, `.github/workflows/release.yml`) read `channel` from `rust-toolchain.toml` as the single source of truth.

To upgrade on your chosen cadence:

1. Update `channel` in `rust-toolchain.toml` to the new Rust release.
2. Verify locally with locked dependencies:
   ```bash
   cargo metadata --locked --format-version 1 > /dev/null
   cargo test --locked -- --test-threads=1
   cargo build --locked --release --target x86_64-pc-windows-gnu
   ```
3. If the minimum supported Rust version changes, update `rust-version` in `Cargo.toml`, `docs/building.md`, and `CLAUDE.md` in the same change.
4. Push the branch and confirm both the `build` and `size` jobs in `.github/workflows/windows.yml` pass before merging.

## Build the Windows app

```bash
cargo build --locked --release --target x86_64-pc-windows-gnu
```

The result is `target/x86_64-pc-windows-gnu/release/mopper.exe` — a single
~5.5 MB file that only uses DLLs every Windows 11 PC already has. No installer.

On a Windows machine with Rust installed, plain `cargo build --locked --release` works too.

`build.rs` embeds the icon (`packaging/mopper.ico`), the application manifest
(`packaging/mopper.manifest`: runs as the user who started it, Windows 10/11,
per-monitor DPI) and version details from `Cargo.toml` into Windows builds,
using `windres` from MinGW-w64 or `rc.exe` with MSVC. Other targets skip it.
`mopper --version` (or `-V`) prints `mopper <version>` and exits.

## Run it on Windows

If you downloaded `mopper.exe` from GitHub Releases or GitHub Actions
(`Mopper-windows` or `Mopper-windows-wgpu-experiment`), verify it before
running:

- **With GitHub CLI** (verifies the signed build provenance attestation and
  matching workflow commit):

  ```powershell
  gh attestation verify mopper.exe -R katariyaVivek/Mopper
  ```

- **With PowerShell** (built into Windows — compare the SHA-256 hash against
  `SHA256SUMS.txt` in the release or download, or the GitHub Actions run
  summary):

  ```powershell
  Get-FileHash .\mopper.exe -Algorithm SHA256
  ```

Windows SmartScreen may warn that the app is from an unknown publisher,
because the build isn't code-signed yet. After verifying the download, choose
**More info › Run anyway**.

Double-click `mopper.exe`. It starts scanning immediately and stops when you
close it. It changes nothing on your drives unless you tick rows and confirm
cleaning them in the dock (decisions 24 and 25).

To open a specific folder or drive directly in the read-only *Inspected folder*
card while the normal scan runs, pass its path on the command line or drag and
drop a folder onto `mopper.exe`:

```powershell
mopper.exe "C:\Users\Alex\Downloads"
mopper.exe D:
```

If several items are dropped onto `mopper.exe`, Mopper opens the first and
ignores the rest. Paths on unscanned external, network, or UNC locations ask for
confirmation before reading the disk (decision 7).

Running as administrator is not required. Without it, a few system folders
(such as `System Volume Information`) can't be read; Mopper says so in the
inspector.

## Measure a scan (no window)

```bash
mopper.exe --report mopper-report.txt
```

Writes time to first finding, per-drive scan time, files counted, peak
memory, timeline rows, and per-group totals while omitting individual findings
and personal paths by default. Pass `--include-paths` to include full finding
paths (with a privacy warning banner at the top of the report). Add the numbers
to `docs/performance.md`.

## Tests

```bash
cargo test --locked
cargo test --locked --profile ci-test  # release-optimized test profile used by CI (no LTO)
```

Tests run on Linux too: Windows-specific calls have non-Windows fallbacks, and
path logic is string-based so Windows paths behave the same everywhere.

A layout test draws the whole window headless in seven states (as scanned;
asking to clean; after cleaning, with refusals and a receipt open; a
leftover open with personal data kept and included; stopped partway with a
row Mopper never cleans open; *Retry as administrator* offered with that
row open; the longest note after retrying, with drive details open) at
widths from 860 to 1920 points, heights 560 and 900, and 100–200% display
scaling (490 frames). It fails if any amount
is elided, runs past its panel or the window, or is split across lines, or
if any text in the header or dock leaves its bar or overlaps another. It
prints the least room left beside an amount. On Windows it uses Segoe UI
from the system, as the app does; on Linux egui's own fonts, so the
Windows CI run is the one that matches what people see.

Some cleanup tests run only on Windows, because they need NTFS: junctions
made with `mklink /J` at the Explorer folder and each folder above it, a file
held open without delete sharing, a read-only file (attributes printed
before and after), a file Windows refuses to delete (an `icacls` deny), a
folder held open while its parents are renamed, and a file held for
deletion that another program tries to change. Tests on both platforms
swap the folder for a link just before it is held, and swap a file after it
was listed (bigger, a hard or symbolic link to an outside file, a same-size
replacement); they inject a listing error, a file-details error and a panic
after one deletion, and print the dock text the user would see. Drive tests
print how each bus type is classified (unknown, iSCSI, Fibre Channel, VHD
and unrecognised buses wait) and trace which folders are listed before and
after the user opts in to a drive; on Windows one prints the runner's own
drives with their bus and hot-plug answer. A UI test paints the window's
*Not counted* note for an AppData on a `\\server\share` path. Real USB,
Thunderbolt and FireWire drives have not been tried: on a PC that has one,
`mopper --report out.txt` lists every drive with its bus, hot-plug answer and
whether it waits for *Scan*.

*Retry as administrator* (decision 20) is tested in three layers. On both
platforms: the request and answer format survives a round trip and refuses
malformed input (wrong header, count or flag, too many folders, an
over-long or relative path, a cut-short answer); only Mopper's pipe names
are accepted; the helper measures like the scan and says when it couldn't
list a folder; the window asks for each refused folder once (only on
drives and in rows Mopper never cleans), changes nothing when permission
is declined, isn't offered while a scan, a clean or a confirmation is under
way, adds what was measured to the tree and to the row, and keeps "≥" on a
folder an administrator was refused too. On Windows only: Mopper starts the
test `.exe` as an ordinary helper process over a real pipe (log line
`RETRY PIPE`), and a helper told the wrong parent process refuses the pipe
so Mopper gets no answer (`RETRY WRONG PARENT`). When the tests run as
administrator, as on CI, one goes through the real `runas` start, which
Windows then allows without a prompt (`RETRY RUNAS` says which case ran).
The prompt itself, and a standard Mopper talking to a helper running as
administrator, need a real PC: `docs/retry-test-prompt.md`.

Under `cargo test` every rule built to be cleaned can be cleaned
(`Rule::may_clean` is on in tests), whatever `rules::DECISION_25` says. The
shipped program has `DECISION_25 = true` (decision 25); a rules test checks
that it cleans exactly the rules decision 25 lists, and only the thumbnail
cache with the switch off. Those tests
delete a whole cache folder but only files older than the scan, and never
more than the scan showed. They recycle a leftover folder as one item, and
around personal data and links inside it. They refuse a leftover that an
installed app or a Start-menu shortcut now claims, and refuse while the
app that uses a cache, or a program started from inside a leftover, is
running (on Linux a copy of `sleep`; on Windows a copy of the test `.exe`
itself, which waits in the ignored `zz_wait_helper` test). A temp folder a
running program was started from is left, and only temp files older than a
week, by both modified and created time, are recycled. On Windows the
recycling goes through the runner's real Recycle Bin (`IFileOperation`),
and one test holds a file open without delete sharing and expects it left
as *in use*. On Linux a test Recycle Bin (a `zz-test-bin` folder) stands in,
and a name containing `zzq-too-big-for-the-bin` plays a file too big for
the Bin, which must be left, not deleted. Where Linux records when a file
was created, tests can't set it, so there the age test expects no temp file
to count as old; Windows can set it, and the test expects the old ones
recycled (its log line `TEMP AGE` says which case ran).

## Formatting and linting

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
```

Run `cargo fmt --all` to format source files before pushing. If the components
aren't installed yet, add them with `rustup component add rustfmt clippy`.

To run these checks automatically before each commit when Rust or Cargo files
are staged, enable the tracked pre-commit hook once per clone:

```bash
git config core.hooksPath .githooks
```

CI (`.github/workflows/windows.yml`) installs the exact toolchain pinned in
`rust-toolchain.toml` in every job and runs every Cargo build, test and Clippy
command with `--locked`. It runs `lint` and `build` in parallel on
`windows-latest` for pull requests, default-branch pushes, and manual
`workflow_dispatch` runs — cancelling superseded pull request runs while
letting default-branch pushes and `workflow_dispatch` runs finish (the event
name is kept in the concurrency group so manual runs never cancel push or
pull request runs) — and runs a third job, `size`, only when the workflow is
triggered manually (`workflow_dispatch`):

- `lint` checks formatting (`cargo fmt --all -- --check`) and runs Clippy in
  strict mode (`cargo clippy --locked --all-targets -- -D warnings`).
- `build` runs every test on `windows-latest`
  with `--nocapture`, so each test's observed result is in the log, along with
  the `rustc` version and the `.exe` size in bytes. Test output names temporary
  folders relative to `%TEMP%`; the test step also redacts the runner's user
  folder name on the way to the log and fails if the raw output contained it.
  It produces and logs the shipped binary (OpenGL only, `panic = "unwind"`) and
  uploads *Mopper-windows*.
- `size` (manual `workflow_dispatch` only) uses Cargo caching and a shared
  `target` directory to build the build-1 commit (`2857afb`), this commit with
  `panic = "abort"`, and this commit with the `wgpu` renderer both ways
  (`--features wgpu`), printing each `.exe` size and uploading the `wgpu` build
  with `panic = "unwind"` as *Mopper-windows-wgpu-experiment* for
  `docs/memory-test-prompt.md` only.

To compare release variants locally (add `--target x86_64-pc-windows-gnu` on
Linux):

```bash
cargo build --locked --release                                          # OpenGL only, panic=unwind (as shipped)
CARGO_PROFILE_RELEASE_PANIC=abort cargo build --locked --release        # OpenGL only, panic=abort
cargo build --locked --release --features wgpu                          # with wgpu, panic=unwind
CARGO_PROFILE_RELEASE_PANIC=abort cargo build --locked --release --features wgpu  # with wgpu, panic=abort
```

Both *Mopper-windows* and *Mopper-windows-wgpu-experiment* upload `mopper.exe`,
`SHA256SUMS.txt`, and `packaging/README.txt`, which tells whoever downloads it
what the build deletes and that cleanup hasn't yet been run on a real PC (kept
14 days). Each job also prints the SHA-256 digest of `mopper.exe` in the GitHub
Actions run summary and publishes a GitHub build provenance attestation
verifiable with `gh attestation verify mopper.exe -R katariyaVivek/Mopper` (or
`Get-FileHash .\mopper.exe -Algorithm SHA256` against `SHA256SUMS.txt`). On
fork pull requests, where GitHub grants a read-only token, `build` still runs
tests, the smoke test, `SHA256SUMS.txt` generation, and *Mopper-windows*
artifact upload, and skips build provenance attestation cleanly. The
runner's scan report stays on the runner and only its timing lines are printed,
because this repository's logs are public.

## Releases

Tagged releases are published by `.github/workflows/release.yml`
(decision 29) without granting write permissions to routine CI runs in
`.github/workflows/windows.yml`. Builds are unsigned.

To cut a release:

1. Update `package.version` in `Cargo.toml` (and refresh `Cargo.lock` with
   `cargo metadata --format-version 1 > /dev/null`), commit, and push.
2. Push a matching Git tag prefixed with `v` (for example `v0.1.0`, or a
   prerelease tag containing a hyphen such as `v0.1.0-rc.1`):

   ```bash
   git tag v0.1.0
   git push origin v0.1.0
   ```

What `.github/workflows/release.yml` does:

- **Build job (`windows-latest`, read-only `contents: read`)**:
  - Verifies the pushed tag matches `package.version` in `Cargo.toml` before
    compiling (fails fast on a mismatch). On stable tags (tags without a
    hyphen), also verifies `CHANGELOG.md` contains a dated
    `## [<version>] - YYYY-MM-DD` heading; prerelease tags and
    `workflow_dispatch` dry runs skip the dated changelog check.
  - Runs the Windows CI test suite
    (`cargo test --locked --profile ci-test -- --nocapture --test-threads=1`) with the
    same runner user-folder redaction check as `.github/workflows/windows.yml`.
  - Builds the default OpenGL-only `mopper.exe` (`panic = "unwind"`), enforces
    the 10 MB maximum file size check (decision 26), and verifies the embedded
    Windows PE `VersionInfo` metadata (`ProductName`, `OriginalFilename`,
    non-empty `FileDescription`, and `FileVersion`/`ProductVersion` matching
    `Cargo.toml`).
  - Runs the `--version` smoke check (asserting exit code `0` and output equal
    to `mopper <version>`) followed by the headless `--report` smoke test,
    printing only the first 7 timing lines so runner paths and folder listings
    stay out of public logs.
  - Generates an ASCII `SHA256SUMS.txt` (`<hash>  mopper.exe`) and writes the
    digest to the run summary.
- **Publish job (`ubuntu-latest`, runs only on `v*.*.*` tag pushes)**:
  - Holds `contents: write`, `id-token: write`, and `attestations: write`.
  - Verifies `SHA256SUMS.txt` against `mopper.exe`, creates a GitHub build
    provenance attestation with `actions/attest-build-provenance`, and runs
    `gh release create --generate-notes` attaching `mopper.exe`,
    `SHA256SUMS.txt`, and `README.txt`.
  - Tags containing a hyphen (such as `v0.1.0-rc.1`) are marked with
    `--prerelease` so stable users stay on the latest stable release.

To test the release pipeline without publishing a GitHub Release, trigger
**Release** manually via `workflow_dispatch`: the `build` job runs all tests,
redaction checks, the 10 MB size check, the PE `VersionInfo` check, the
`--version` and `--report` smoke tests, and checksum generation, while skipping
the tag/changelog validation and the `publish` job.

### WinGet publishing

Automated WinGet submission lives in `.github/workflows/winget.yml` and relies
on `.github/workflows/release.yml` (merged in PR #67) to build, verify, and
upload `mopper.exe`, `SHA256SUMS.txt`, and `README.txt` to GitHub Releases.

Before enabling WinGet publishing, complete these prerequisites:

1. **Governance approval**: Submitting packages to `microsoft/winget-pkgs` and
   publishing public WinGet packages requires an explicit owner decision
   superseding decision 21 (separate from decision 29, which covers GitHub
   Releases only).
2. **One-time initial baseline submission**: `vedantmgoyal9/winget-releaser`
   updates existing packages in `microsoft/winget-pkgs` and cannot create a
   package for the first time. After publishing the first tagged GitHub Release
   via `.github/workflows/release.yml`:
   - Copy the multi-file portable manifest templates in `packaging/winget/`
     (`katariyaVivek.Mopper.yaml`, `katariyaVivek.Mopper.installer.yaml`, and
     `katariyaVivek.Mopper.locale.en-US.yaml`).
   - Update `PackageVersion`, `InstallerUrl`, `LicenseUrl`, and
     `ReleaseNotesUrl` to match the release tag, and replace `InstallerSha256`
     with the SHA-256 digest from that release's `SHA256SUMS.txt`.
   - Validate the manifests on Windows with `winget validate --manifest <dir>`
     and open the initial pull request to `microsoft/winget-pkgs` under
     `manifests/k/katariyaVivek/Mopper/<version>/`.
3. **Configure `WINGET_TOKEN`**:
   - Fork `microsoft/winget-pkgs` under the repository owner's GitHub account
     (`katariyaVivek`).
   - Create a classic GitHub Personal Access Token (PAT) with the `public_repo`
     and `workflow` scopes (fine-grained PATs are not supported by
     `winget-releaser`).
   - Store the token as the `WINGET_TOKEN` repository secret in GitHub Actions.

Once the baseline manifest is merged and `WINGET_TOKEN` is configured:

- A successful **Release** workflow run for a non-prerelease tag automatically
  triggers `.github/workflows/winget.yml` (through `workflow_run`, because a
  release published with `GITHUB_TOKEN` cannot start other workflows), which downloads the release metadata, computes
  the `mopper.exe` SHA-256 hash, and opens a pull request to
  `microsoft/winget-pkgs`.
- To retry or submit a specific release manually, run **Publish to WinGet** via
  `workflow_dispatch` and provide the `release_tag` input (for example,
  `v0.1.0`).
- If `WINGET_TOKEN` is not configured or the baseline manifest has not yet been
  merged into `microsoft/winget-pkgs`, a release-triggered run skips the
  submission with a notice (so publishing a GitHub Release never turns red),
  and a manual `workflow_dispatch` run fails fast with an actionable error.

Until Authenticode code signing is adopted separately, `mopper.exe` remains
unsigned and WinGet users may still see Windows SmartScreen prompts when running
it for the first time.

## Dependency security audit

`.github/workflows/audit.yml` runs `cargo audit` on `ubuntu-latest` for pull
requests, pushes to the default branch, and on a daily schedule, failing when
`Cargo.lock` contains an active RustSec vulnerability advisory.

To run the same check locally:

```bash
cargo install cargo-audit --locked
cargo audit
```

`.cargo/audit.toml` lists the advisories the check skips, each with its reason
and when to remove it. Only skip one that can't affect `mopper.exe` and has no
upgrade available.

## Developing on Linux

`cargo run` opens the UI against your Linux filesystem. To simulate a Windows
layout, point the environment at a fake drive:

| Variable | Meaning |
|----------|---------|
| `MOPPER_SCAN_ROOT` | Folder to treat as the drive (default `/`). |
| `LOCALAPPDATA`, `APPDATA`, `TEMP`, `ProgramData`, `ProgramFiles`, `ProgramFiles(x86)`, `SystemRoot`, `USERPROFILE` | Same meaning as on Windows. |
| `MOPPER_FAKE_APPS` | Installed apps: `Name\|Publisher\|InstallLocation\|Marker;…`. An app with a marker file can be uninstalled (decision 27): Mopper starts nothing and waits; delete the marker file to play the uninstaller finishing. Apps whose marker is gone aren't listed, as Windows wouldn't list them. |
| `MOPPER_DEMO_TOTAL`, `MOPPER_DEMO_FREE` | Drive size and free space in bytes. |

History (decision 19), once turned on in the window, is kept in
`$LOCALAPPDATA/Mopper/history.txt`; without `LOCALAPPDATA` the window says
history isn't available. Used space and standard folders are kept only for
a drive with a letter (`C:`), so on Linux only catalog rows are kept.

`cargo run --release --features heap-stats` logs Mopper's own heap and the
process RSS every second (Linux; memory experiments only).

`MOPPER_RENDERER`, `WGPU_BACKEND` and `MOPPER_ADAPTER` choose how the window
is drawn (memory experiment, see `docs/performance.md`). They need the wgpu
renderer, which the shipped build leaves out (decision 26): build it with
`cargo build --release --features wgpu`, or use CI's
*Mopper-windows-wgpu-experiment* download. Without it, Mopper draws with
OpenGL whatever they say.

`MOPPER_THREADS`, `MOPPER_PRIORITY` and `MOPPER_DRIVES` are test-only scan
settings (see `docs/performance.md`); they work on Windows too.

Sparse files (`truncate -s 2G file`) make realistic sizes without using disk.
