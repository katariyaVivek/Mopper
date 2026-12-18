# AGENTS.md

Instructions for coding agents and contributors working in the Mopper repository.

## One-time local setup

Enable the repository's Git pre-commit hook after cloning (works on Linux, macOS, and Git for Windows):

```bash
git config core.hooksPath .githooks
```

The tracked `.githooks/pre-commit` script runs `cargo fmt --all -- --check` and
`cargo clippy --all-targets -- -D warnings` before each commit.

## Local verification commands

Run these checks before committing or finishing a task:

```bash
cargo fmt --all -- --check                # verify formatting matches rustfmt.toml
cargo clippy --all-targets -- -D warnings # lint all targets with warnings denied
cargo test                                # unit and UI tests (runs on Linux and Windows)
```

To auto-format Rust code:

```bash
cargo fmt --all
```

## Project conventions

- Follow the product boundaries and UI/performance conventions in `CLAUDE.md` and `docs/decisions.md`.
- Keep `docs/decisions.md`, `docs/architecture.md`, `docs/performance.md`, and `docs/building.md` updated in the same change when behavior, architecture, or workflows change.
- Do not silence clippy warnings with `#[allow(...)]` unless a lint is a proven false positive with a brief justification.
- Windows-only code lives behind `#[cfg(windows)]` with a non-Windows fallback so `cargo test` and `cargo clippy --all-targets` pass on Linux as well as Windows.
