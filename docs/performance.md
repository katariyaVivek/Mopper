# Performance targets

From decision 6: the two measures that matter most are **time to the first
useful result** and **how responsive the PC stays during a scan**.

The window's header shows each drive's file count and scan time. Everything
else comes from `mopper --report <new file>` (timings, settings, a timeline
every 5 s, peak memory). The full test procedure, run by Claude Code on the
owner's PC, is `docs/perf-test-prompt.md`.

| Measure | Target for build 1 | How it's measured |
|---------|-------------------|-------------------|
| Time to first finding | < 1 s after launch | `--report`: "First finding" (process start to first finding) |
| Full C: scan | Reported, not yet targeted | Header and `--report`: per-drive walk time |
| PC responsiveness | No noticeable stutter in a game or video call during a scan | `docs/perf-test-prompt.md`: disk latency and timer stalls of a foreground probe, plus the owner's rating |
| Mopper memory | < 100 MB working set on a 1 TB drive | `--report`: peak memory |
| Download size | < 10 MB single `.exe` | Release build size |

## Test-only settings

Read by the scanner so tests can compare settings without a new build. The
product never sets them.

| Variable | Default | Effect |
|---|---|---|
| `MOPPER_THREADS` | half the CPU threads, 2 to 6 | Walker threads |
| `MOPPER_PRIORITY` | background | `normal` skips Windows background mode |
| `MOPPER_DRIVES` | all internal | e.g. `C` walks only C: |

## Results log

Record real measurements here as we test on real PCs.

| Date | PC / drive | Files | First finding | C: scan | Memory | Notes |
|------|-----------|-------|---------------|---------|--------|-------|
| 2026-12-04 | **Your Windows PC**, C: 150 GB (127 GB used) + D:, E: | 938,255 on C: | 0.69 s | 62.3 s | 110 MB with window | First real run. Scan runs in background I/O mode, which trades speed for responsiveness; we need to see how much that costs. |
| 2026-12-04 | Linux dev container, `/usr` (not Windows — walker sanity check only) | 99,548 | 0.008 s | 0.38 s cold cache, 0.06 s warm | 4.5 MB (no window) | Linux path also stats every file; Windows path doesn't need to. |
| 2026-12-04 | Linux dev container, fake 137 GB Windows layout | 41 | 0.04 s (with window, release) | <0.01 s | ~110 MB with window | Window memory here is inflated by the software OpenGL renderer; needs a real Windows measurement. |
| 2026-12-04 | Linux dev container, demo layout, one-screen UI (debug build) | 43 | — | <0.01 s | — | Idle check: 0 CPU ticks over 5 s after the scan finished, so the window draws nothing at idle. Still to measure on Windows: speed vs stutter, DPI, narrow widths. |
