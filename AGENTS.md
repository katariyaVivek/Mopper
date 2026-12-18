# Agent Instructions

Follow the product decisions, safety boundaries, and coding conventions in `CLAUDE.md`.

## CI Verification Commands

The PR validation workflow (`.github/workflows/windows.yml`, triggered on `push`, `workflow_dispatch`, and `pull_request` from forks) runs these exact commands on `windows-latest`:

- **Tests (with runner username redaction check)**:
  ```bash
  cargo test --release -- --nocapture --test-threads=1
  ```
  CI pipes output through `sed -E 's/runner~1|runneradmin/<user>/Ig'` and fails if raw test output contains `runner~1` or `runneradmin`. Tests must keep naming temporary directories relative to `%TEMP%` rather than printing the user profile path.

- **Release build**:
  ```bash
  cargo build --release
  ```
  Packages `target/release/mopper.exe` and `packaging/README.txt` into the `Mopper-windows` artifact.

- **Headless smoke test**:
  ```powershell
  .\target\release\mopper.exe --report mopper-report.txt
  ```
  Must exit `0`. CI prints only the first 7 lines (`Get-Content mopper-report.txt -TotalCount 7`) so public logs never expose runner paths.

The five-way binary size workflow (`.github/workflows/windows-size.yml`, triggered on `push` and `workflow_dispatch`) builds commit `2857afb6b0cb30e3d85807bace230f23552054c9` alongside the current commit with and without `CARGO_PROFILE_RELEASE_PANIC=abort` and `--features wgpu`, and uploads the `wgpu` `panic = "unwind"` build as `Mopper-windows-wgpu-experiment`.

## Local Verification Commands

```bash
cargo test -- --test-threads=1                       # fast debug unit tests (Linux or Windows)
cargo test --release -- --nocapture --test-threads=1 # matches CI test command
cargo build --release                                # native release build (matches CI on Windows)
cargo build --release --target x86_64-pc-windows-gnu # Windows .exe from Linux (needs mingw-w64)
cargo run                                            # run the UI locally (Linux dev only)
./target/release/mopper --report mopper-report.txt   # headless smoke test: timings + findings
```
