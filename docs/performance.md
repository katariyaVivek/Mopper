# Performance targets

From decision 6: the two measures that matter most are **time to the first
useful result** and **how responsive the PC stays during a scan**.

Mopper shows its own numbers in the footer of the window, so every test run
produces a measurement.

| Measure | Target for build 1 | How it's measured |
|---------|-------------------|-------------------|
| Time to first finding | < 1 s after launch | Footer: "First finding in …" (from process start to the first finding row) |
| Full C: scan | Reported, not yet targeted | Footer: per-drive scan time |
| PC responsiveness | No noticeable stutter in a game or video call during a scan | Manual check; scanner runs in Windows background mode |
| Mopper memory | < 100 MB working set on a 1 TB drive | Footer: current memory use |
| Download size | < 10 MB single `.exe` | Release build size |

## Results log

Record real measurements here as we test on real PCs.

| Date | PC / drive | Files | First finding | C: scan | Memory | Notes |
|------|-----------|-------|---------------|---------|--------|-------|
| 2026-12-04 | **Your Windows PC**, C: 150 GB (127 GB used) + D:, E: | 938,255 on C: | 0.69 s | 62.3 s | 110 MB with window | First real run. Scan runs in background I/O mode, which trades speed for responsiveness; we need to see how much that costs. |
| 2026-12-04 | Linux dev container, `/usr` (not Windows — walker sanity check only) | 99,548 | 0.008 s | 0.38 s cold cache, 0.06 s warm | 4.5 MB (no window) | Linux path also stats every file; Windows path doesn't need to. |
| 2026-12-04 | Linux dev container, fake 137 GB Windows layout | 41 | 0.04 s (with window, release) | <0.01 s | ~110 MB with window | Window memory here is inflated by the software OpenGL renderer; needs a real Windows measurement. |
| 2026-12-04 | Linux dev container, demo layout, one-screen UI (debug build) | 43 | — | <0.01 s | — | Idle check: 0 CPU ticks over 5 s after the scan finished, so the window draws nothing at idle. Still to measure on Windows: speed vs stutter, DPI, narrow widths. |
