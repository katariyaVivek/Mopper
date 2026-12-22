# Mopper

A Windows 11 desktop cleaner that explains what's using your disk, what
removing it would do, and why it thinks so. Rust + egui, single `.exe`.

**What Mopper may clean** (decisions 24 and 25): File Explorer's thumbnail and
icon cache files (decision 24) and, by the owner's decision 25 (switched on
2026-12-14), the other rules in `rules.rs` built for it (rebuilt caches
deleted, everything else sent to the Recycle Bin, decision 10), each only
after the user ticks it and confirms in the dock. That code lives in
`src/clean.rs` and nowhere else; it runs only for a rule whose `cleanup`
switch is on, for decision 25 rules only while `rules::DECISION_25` is true,
and for developer cache rules (decision 28) only while `rules::DECISION_28`
is true (currently `false`, read-only until the owner enables it).

**What Mopper may write** (decision 19): once the user clicks *Turn on
history*, one small file, `%LOCALAPPDATA%\Mopper\history.txt`, holding sizes
per catalog rule, standard folder and drive, never file or folder names.
`src/history.rs` is the only code that writes it; *Forget history* deletes
it.

**What Mopper may start** (decision 27): an installed app's own uninstaller,
the one Windows Settings runs (never a quiet or forced one), only after the
user clicks *Uninstall* and then *Uninstall {app}*. `src/uninstall.rs` and
`platform::start_uninstaller` are the only code that does it. Mopper never
removes an app or changes the registry itself; what the app left is
recycled only through `clean.rs`, after the user clicks *Recycle*.

Everything else stays read-only: nothing may delete, move, rename or write
to the user's drives. Turning `cleanup` on for another rule, keeping
anything else in the history, starting any other program that changes
things, or adding any other destructive action or write, needs an explicit
decision from the user first.

## Docs — keep these updated in the same change as the code

- `docs/decisions.md` — every product decision we've agreed on. Add new ones
  here as they're made; follow them when writing code.
- `docs/architecture.md` — modules, scan phases, memory and responsiveness
  design. Update when modules or phases change.
- `docs/performance.md` — targets and a results log of real measurements.
- `docs/building.md` — how to build, test and run.

## Commands

Requires Rust 1.95 or newer (`rust-version = "1.95"` in `Cargo.toml`); `rustup` automatically uses the toolchain pinned in `rust-toolchain.toml`.

```bash
git config core.hooksPath .githooks                                               # enable tracked pre-commit hook (runs fmt + clippy on Rust changes)
cargo metadata --locked --format-version 1 > /dev/null                            # verify Cargo.lock matches Cargo.toml
cargo fmt --all -- --check                                                        # formatting check (enforced by CI lint job)
cargo clippy --locked --all-targets -- -D warnings                                # strict Clippy check (enforced by CI lint job)
cargo test --locked                                                               # unit tests (local dev profile; runs on Linux too)
cargo test --locked --profile ci-test                                             # unit tests with CI's optimized no-LTO profile (matches CI)
cargo audit                                                                       # check Cargo.lock for RustSec advisories (needs `cargo install cargo-audit --locked`)
cargo build --locked --release --target x86_64-pc-windows-gnu                     # Windows .exe from Linux (needs mingw-w64)
CARGO_PROFILE_RELEASE_PANIC=abort cargo build --locked --release                  # release variant: OpenGL only, panic=abort
cargo build --locked --release --features wgpu                                    # release variant: with wgpu, panic=unwind
CARGO_PROFILE_RELEASE_PANIC=abort cargo build --locked --release --features wgpu  # release variant: with wgpu, panic=abort
cargo run                                                                         # run the UI locally (Linux dev only)
mopper --report out.txt                                                           # headless scan: timings + findings
```

CI's `size` job in `.github/workflows/windows.yml` runs only on manual
`workflow_dispatch` (default-branch pushes and pull requests run `lint` and
`build`) and pairs *Mopper-windows* with *Mopper-windows-wgpu-experiment* in
the same run.

## Conventions

- Visual style is **Water** on **one screen** (decisions 16–17): no sidebar,
  tabs or pages; everything opens in place. Layout, palette and type are in
  `docs/wireframes.md`. Never let a size be truncated or pushed off-screen.

- UI copy: consequence first, then evidence (decision 8). Plain English, no
  jargon. Say what Mopper *doesn't* know rather than guessing.
- Uncertain findings (`Confidence::Possible`) are never pre-selected (decision 9).
  Caches found only by folder layout are `Possible` and would be recycled.
- What the scan measures and what cleanup deletes use the same test
  (`rules::covers`, the finding's `Scope`). Never clean a finding's root path
  directly.
- Overview has exactly two fixed groups; rows inside a group never reorder on
  their own (decision 12).
- Personal data inside a finding is kept by default and shown as a collapsed
  summary (decision 13).
- Performance: anything on the scan path must avoid per-file allocations and
  per-file syscalls beyond the directory enumeration itself. Small folders are
  folded into their parent (see `walk.rs`).
- Windows-only code lives behind `#[cfg(windows)]` in `platform.rs` / `walk.rs`
  with a non-Windows fallback, so `cargo test` works on Linux.
