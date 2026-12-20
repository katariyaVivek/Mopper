# Release Notes & Labeling Guide

This guide explains how pull requests are labeled for GitHub's automatically generated release notes and how to update `CHANGELOG.md` before cutting a tagged release.

## Pull Request Label Taxonomy

Apply one primary category label to each pull request before merging so `.github/release.yml` groups it accurately when `.github/workflows/release.yml` runs `gh release create --generate-notes --verify-tag`:

| Label | Release Notes Section | When to Use |
|-------|-----------------------|-------------|
| `enhancement`, `accessibility` *(alias: `feature`)* | **New Features** | New user-facing capabilities, accessibility improvements, rules, or CLI flags. |
| `bug` | **Bug Fixes** | Fixes for incorrect behavior, crashes, UI glitches, or safety edge cases. |
| `security` *(optional)* | **Security** | Security hardening, permission/handle checks, or vulnerability fixes. |
| `documentation` | **Documentation** | Updates to `README.md`, `CHANGELOG.md`, `packaging/README.txt`, or `docs/`. |
| `github_actions`, `rust` *(alias: `maintenance`)* | **Maintenance** | Refactoring, Rust/Cargo maintenance, test coverage, CI/workflow improvements, or tooling updates. |
| `dependencies` | *(Excluded)* | Automated or routine dependency bumps (also excluded when authored by `dependabot[bot]`). |

> **Note on optional labels**: Maintainers can optionally create `security`, `maintenance`, or `feature` labels in GitHub later. `.github/release.yml` already recognizes them as aliases, and they are harmlessly ignored until created.

### How `.github/release.yml` Groups Changes

- **Explicit categories**: Pull requests carrying `enhancement`, `accessibility` (or `feature`), `bug`, `security`, `documentation`, or `github_actions`/`rust` (or `maintenance`) are placed under their corresponding heading in the order listed above.
- **Excluded noise**: Pull requests labeled `dependencies` (even if also labeled `github_actions` or `rust`) or authored by `dependabot[bot]` (from `.github/dependabot.yml`) are omitted from generated release notes because exclusions are evaluated before categories.
- **Fallback category**: Any merged pull request without one of the labels above falls into **Other Changes** (`labels: ["*"]`) so nothing is silently dropped.

## Pre-Tag Changelog Checklist

Before pushing a `vX.Y.Z` tag (which triggers `.github/workflows/release.yml`):

1. **Audit merged PR labels**: Review pull requests merged since the previous tag and apply the appropriate label (`enhancement`, `accessibility`, `bug`, `documentation`, `github_actions`, `rust`, `dependencies`, or optional `feature`/`security`/`maintenance` if created) to any unlabeled PRs.
2. **Verify crate version**: Confirm `package.version` in `Cargo.toml` matches the target release version `X.Y.Z` (and refresh `Cargo.lock` with `cargo metadata --format-version 1 > /dev/null` if bumped). `.github/workflows/release.yml` fails fast if the `vX.Y.Z` tag does not match `Cargo.toml`.
3. **Promote `CHANGELOG.md` entries**:
   - Move notable user-facing items from `## [Unreleased]` into a new dated heading: `## [X.Y.Z] - YYYY-MM-DD` (following [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/)). `.github/workflows/release.yml` automatically enforces this dated heading on stable `vX.Y.Z` tags and fails fast if it is missing (hyphenated prerelease tags such as `vX.Y.Z-rc.1` and `workflow_dispatch` dry runs skip the dated changelog gate).
   - Keep only the subsections (`Added`, `Changed`, `Fixed`, `Security`) that have entries under the new version, and reset `## [Unreleased]` for upcoming work.
   - Update the reference links at the bottom of `CHANGELOG.md` to compare `vX.Y.Z` against the previous tag (or link directly to the tag for the initial release).
4. **Confirm verification docs**: Ensure `packaging/README.txt` and root `README.md` still accurately reflect build verification (`gh attestation verify` and `SHA256SUMS.txt`) and any testing caveats for the release.
5. **Commit, push, and tag**:
   ```bash
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```
   `.github/workflows/release.yml` will automatically validate the tag version (and dated `CHANGELOG.md` heading on stable tags), build `mopper.exe`, run the Windows test suite, size/PE `VersionInfo` checks, and `--version`/`--report` smoke checks, generate `SHA256SUMS.txt`, attest build provenance, and publish the GitHub Release using `.github/release.yml` via `gh release create --generate-notes --verify-tag`.
