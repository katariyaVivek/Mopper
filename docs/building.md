# Building, testing and running

## Requirements

- Rust (stable, 1.85 or newer).
- To build the Windows `.exe` from Linux: the `x86_64-pc-windows-gnu` target and MinGW-w64.

```bash
rustup target add x86_64-pc-windows-gnu
```

```bash
sudo apt-get install -y gcc-mingw-w64-x86-64
```

## Build the Windows app

```bash
cargo build --release --target x86_64-pc-windows-gnu
```

The result is `target/x86_64-pc-windows-gnu/release/mopper.exe` — a single
~5.5 MB file that only uses DLLs every Windows 11 PC already has. No installer.

On a Windows machine with Rust installed, plain `cargo build --release` works too.

## Run it on Windows

Double-click `mopper.exe`. It starts scanning immediately and stops when you
close it. It never writes to your drives.

Windows SmartScreen may warn that the app is from an unknown publisher,
because the build isn't code-signed yet. Choose **More info › Run anyway**.

Running as administrator is not required. Without it, a few system folders
(such as `System Volume Information`) can't be read; Mopper says so in the
inspector.

## Measure a scan (no window)

```bash
mopper.exe --report mopper-report.txt
```

Writes time to first finding, per-drive scan time, files counted, peak
memory, and every finding with its paths. Add the numbers to
`docs/performance.md`.

## Tests

```bash
cargo test
```

Tests run on Linux too: Windows-specific calls have non-Windows fallbacks, and
path logic is string-based so Windows paths behave the same everywhere.

Some cleanup tests run only on Windows, because they need NTFS: junctions
made with `mklink /J` at the Explorer folder and each folder above it, a file
held open without delete sharing, a read-only file, a file Windows refuses
to delete (an `icacls` deny), and a folder held open while its parents are
renamed. CI (`.github/workflows/windows.yml`) runs every test on
`windows-latest` with `--nocapture`, so each test's observed result is in the
log, along with the `rustc` version and the `.exe` size in bytes. CI uploads
only `mopper.exe` (kept 14 days); the runner's scan report stays on the
runner and only its timing lines are printed, because this repository's logs
are public.

## Developing on Linux

`cargo run` opens the UI against your Linux filesystem. To simulate a Windows
layout, point the environment at a fake drive:

| Variable | Meaning |
|----------|---------|
| `MOPPER_SCAN_ROOT` | Folder to treat as the drive (default `/`). |
| `LOCALAPPDATA`, `APPDATA`, `TEMP`, `ProgramData`, `ProgramFiles`, `ProgramFiles(x86)`, `SystemRoot`, `USERPROFILE` | Same meaning as on Windows. |
| `MOPPER_FAKE_APPS` | Installed apps: `Name\|Publisher\|InstallLocation;…` |
| `MOPPER_DEMO_TOTAL`, `MOPPER_DEMO_FREE` | Drive size and free space in bytes. |

`cargo run --release --features heap-stats` logs Mopper's own heap and the
process RSS every second (Linux; memory experiments only).

`MOPPER_RENDERER`, `WGPU_BACKEND` and `MOPPER_ADAPTER` choose how the window
is drawn (memory experiment, see `docs/performance.md`).

`MOPPER_THREADS`, `MOPPER_PRIORITY` and `MOPPER_DRIVES` are test-only scan
settings (see `docs/performance.md`); they work on Windows too.

Sparse files (`truncate -s 2G file`) make realistic sizes without using disk.
