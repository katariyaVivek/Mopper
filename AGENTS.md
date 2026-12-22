# Agent & Contributor Guide

Follow the product guardrails, design conventions, and documentation rules in
`CLAUDE.md` and `docs/`.

## Local Checks (Required Before Pushing)

Run the same checks enforced by the `lint` and `build` jobs in
`.github/workflows/windows.yml`:

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --locked --profile ci-test  # release-optimized test profile used by CI (no LTO)
```

To run the formatting and Clippy checks automatically on `git commit`, enable
the tracked pre-commit hook once per clone:

```bash
git config core.hooksPath .githooks
```

If `rustfmt` or `clippy` are not installed in your toolchain, install them with:

```bash
rustup component add rustfmt clippy
```

Format code with `cargo fmt --all`. Fix Clippy warnings directly rather than
suppressing them with `#[allow(...)]` attributes. When modifying Windows-only
`#[cfg(windows)]` code from Linux, also verify:

```bash
cargo clippy --locked --all-targets --target x86_64-pc-windows-gnu -- -D warnings
```
