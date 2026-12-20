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
| Mopper memory | < 100 MB working set on a 1 TB drive | `--report`: "Peak memory seen" = the highest `WorkingSetSize` (`GetProcessMemoryInfo`), sampled about every 250 ms, so a lower bound. The window runs in `docs/perf-test-prompt.md` record WMI `WorkingSetPrivate` (private working set, which is smaller than the working set) once a second |
| Download size | < 10 MB single `.exe` | Release build size, printed in bytes by CI ("mopper.exe bytes") |

## Test-only settings

Read by the scanner so tests can compare settings without a new build. The
product never sets them.

| Variable | Default | Effect |
|---|---|---|
| `MOPPER_THREADS` | half the CPU threads, 2 to 6 | Walker threads |
| `MOPPER_PRIORITY` | adaptive (decision 23) | `background` = always background mode (the old default); `normal` = never |
| `MOPPER_DRIVES` | all internal | e.g. `C` walks only C: |

## Results log

Record real measurements here as we test on real PCs.

| Date | PC / drive | Files | First finding | C: scan | Memory | Notes |
|------|-----------|-------|---------------|---------|--------|-------|
| 2026-12-04 | **Your Windows PC**, C: 150 GB (127 GB used) + D:, E: | 938,255 on C: | 0.69 s | 62.3 s | 110 MB with window | First real run. Scan runs in background I/O mode, which trades speed for responsiveness; we need to see how much that costs. |
| 2026-12-04 | Linux dev container, `/usr` (not Windows — walker sanity check only) | 99,548 | 0.008 s | 0.38 s cold cache, 0.06 s warm | 4.5 MB (no window) | Linux path also stats every file; Windows path doesn't need to. |
| 2026-12-04 | Linux dev container, fake 137 GB Windows layout | 41 | 0.04 s (with window, release) | <0.01 s | ~110 MB with window | Window memory here is inflated by the software OpenGL renderer; needs a real Windows measurement. |
| 2026-12-04 | Linux dev container, demo layout, one-screen UI (debug build) | 43 | — | <0.01 s | — | Idle check: 0 CPU ticks over 5 s after the scan finished, so the window draws nothing at idle. Still to measure on Windows: speed vs stutter, DPI, narrow widths. |
| 2026-12-05 | **Owner's PC** (Windows reports Ryzen 5 7430U, 7.4 GB RAM, Micron 512 GB NVMe; Quick Heal antivirus; fresh boot), C: only, `docs/perf-test-prompt.md` | 943,814 on C: (256,522 folders) | 0.044 s | 38.1 s (6 threads, background); 28.2–38.6 s across 3 identical runs | 28 MB headless, 113 MB with window | See "2026-12-05 test" below. |

### 2026-12-05 test (owner's PC, full summary in the session)

| Run | Threads / priority | C: walk | Probe read p95 / max | Stalls > 100 ms |
|---|---|---|---|---|
| Baseline | not running | – | 1.6 / 1.8 ms | 0 |
| 1, 2, 7 | 6 / background | 38.1, 38.6, 28.2 s | 1.4–30.6 / 1.8–110 ms * | 0 |
| 3 | 2 / background | 46.5 s | 1.4 / 1.5 ms | 0 |
| 4 | 1 / background | 58.9 s | 2.0 / 2.9 ms | 0 |
| 5 | 6 / normal | **11.5 s** | 6.0 / 7.5 ms | 0 |
| 6 | 2 / normal | 21.6 s | 5.3 / 9.1 ms | 0 |
| Window | defaults, C: + D: + E: | 77 s | 3.6 / 49 ms | 0 |

\* Run 2's spike came from the antivirus updating at the same time (27.9 MB/s avg), not Mopper.

- **Background mode is the main brake**: 3.3× slower on a quiet disk, and it
  starves when another app is busy (the owner's earlier run, during an Office
  update with 86% memory used: about 80k files in 400 s).
- **The walk is bound by folders per second, not files**: about 7–8k
  folders/s at background priority and 22k at normal. The last ~100k folders
  on C: are nearly empty, so the file count stalls while folders keep rising.
- **Normal priority was not noticeable**: foreground reads stayed under 10 ms
  and there were no timer stalls. The owner rated the window run "smooth like
  normal, maybe 1.5" out of 5.
- **Window mode uses 113 MB** of private working set (WMI
  `WorkingSetPrivate`, per-second peak, per `docs/perf-test-prompt.md`)
  against 28 MB headless. The target is the full working set, which is at
  least this, so it is over the 100 MB target. Investigated below.
- Hard page reads rose to 2–8k/s during scans (NTFS metadata, scaling with
  Mopper's IO). Worth watching on a 7.4 GB PC, where memory is tight.

### Window memory (2026-12-05)

Mopper's own heap, counted with `--features heap-stats` (Linux, window open):

| Case | Rust heap now / peak | Process RSS |
|---|---|---|
| Demo layout | 3.8 / 6.3 MB | 117 MB |
| Whole container, 254k files | 4.1 / 5.8 MB | 118 MB |

So Mopper's data is a few MB; the rest of the window's memory is the graphics
stack (on Windows, the GPU vendor's OpenGL driver). The build can now draw
with either OpenGL (glow, default) or wgpu (`MOPPER_RENDERER=wgpu`, with
`WGPU_BACKEND=dx12|vulkan` and `MOPPER_ADAPTER=cpu` for WARP). The wgpu path
draws the same screen (checked on Linux with Mesa's software Vulkan).
`docs/memory-test-prompt.md` measures each on Windows; it has not been run
yet, so which renderer uses less memory on a real PC is not known. On
2026-12-14 the owner dropped wgpu from the shipped build (decision 26): it
was never the default and cost about 6.2 MB. It can still be built
(`--features wgpu`) for the memory test, and comes back only if that test
shows it is clearly lighter.

Correction (2026-12-09): this paragraph used to say that carrying both
renderers makes the `.exe` "10.4 MB instead of 5.7 MB". No build log,
toolchain or target was recorded for those numbers, and CI later measured
build 1 (which carries both) at 10,092,032 bytes, not 10.4 MB. Both numbers
are withdrawn. The `wgpu` renderer is now a Cargo feature (on by default until decision 26, so
the shipped build is unchanged) and CI's `size` job builds without it; see
*Executable size* below for measured bytes.

### Executable size (2026-12-08, CI)

Built by the `size` job of run 48107791041 on one `windows-latest` runner,
rustc 1.100.1, same settings except `panic`:

| Build | `mopper.exe` bytes | MiB |
|---|---|---|
| 2857afb (build 1 code, `panic = "abort"`) | 10,092,032 | 9.62 |
| 1e57748, `panic = "abort"` | 10,109,952 | 9.64 |
| 1e57748 as shipped, `panic = "unwind"` | 12,816,384 | 12.22 |

- The cleanup and drive-consent code adds 17,920 bytes. Unwinding adds
  2,706,432 bytes and puts the `.exe` over the < 10 MB target.
- Unwinding is what lets the window say what was deleted if the cleaner
  thread panics (`app.rs`, `finish_cleaning`); with `abort` a panic closes
  Mopper with no report. Keeping it, or getting the size back another way
  (dropping one renderer, measured below), is the owner's call and still
  open.
- The same run's headless smoke scan of the runner (not a user PC, not
  comparable with the rows above): first finding 0.122 s, peak memory seen
  24.4 MB, 612 installed programs read.

### Executable size by renderer (2026-12-09, CI)

Built by the `size` job of run 48243120868 (commit b0d6810) on one
`windows-latest` runner, rustc 1.100.1. "OpenGL only" is
`--no-default-features`, which leaves out the `wgpu` renderer:

| Build | `mopper.exe` bytes | MiB |
|---|---|---|
| 2857afb (build 1 code, both renderers, `panic = "abort"`) | 10,092,032 | 9.62 |
| b0d6810, both renderers, `panic = "abort"` | 10,122,240 | 9.65 |
| b0d6810 as shipped, both renderers, `panic = "unwind"` | 12,829,184 | 12.23 |
| b0d6810, OpenGL only, `panic = "unwind"` | 6,616,064 | 6.31 |
| b0d6810, OpenGL only, `panic = "abort"` | 5,535,232 | 5.28 |

- The wgpu renderer costs 6,213,120 bytes with unwinding and 4,587,008
  with `abort`. Unwinding costs 2,706,944 bytes with both renderers and
  1,080,832 with OpenGL only.
- So OpenGL only with unwinding (6.6 MB) meets the < 10 MB target and keeps
  the "stopped partway" report. Whether OpenGL is also the lighter renderer
  in memory is not known: that needs `docs/memory-test-prompt.md` on a real
  PC (a CI runner has no GPU, so its OpenGL is not the one users get).
  Removing wgpu is the owner's call.

### Executable size after the proposed cleanup, Scan again and Retry as administrator (2026-12-13, CI)

Built by the `size` job of run 49154129790 (commit d9894fb) on one
`windows-latest` runner, rustc 1.100.1. Since b0d6810 (table above) this
adds the cleanup built for decision 25 (switched off, but compiled in),
the Recycle Bin through `IFileOperation`, *Scan again* and *Retry as
administrator*:

| Build | `mopper.exe` bytes | MiB | Change from b0d6810 |
|---|---|---|---|
| 2857afb (build 1 code, both renderers, `panic = "abort"`) | 10,092,032 | 9.62 | — |
| d9894fb, both renderers, `panic = "abort"` | 10,216,448 | 9.74 | +94,208 |
| d9894fb as shipped, both renderers, `panic = "unwind"` | 12,995,072 | 12.39 | +165,888 |
| d9894fb, OpenGL only, `panic = "unwind"` | 6,783,488 | 6.47 | +167,424 |
| d9894fb, OpenGL only, `panic = "abort"` | 5,630,976 | 5.37 | +95,744 |

- All of that work costs about 0.1–0.17 MB. Unwinding still costs about
  2.8 MB with both renderers, and the wgpu renderer about 6.2 MB. OpenGL
  only with unwinding (6.5 MiB) still meets the < 10 MB target. Removing
  wgpu was then the owner's call: decision 26 drops it from the shipped
  build.
- The same run's headless smoke scan of the runner (not a user PC): first
  finding 0.146 s, whole scan 347 s, peak memory seen 24.5 MB (run
  49150216214, commit bd0fc36: 0.084 s, 333 s, 24.6 MB; runners vary).

### Executable size with history and uninstall (2026-12-14, CI)

Built by the `size` job of run 49231742768 (commit 4bcba11) on one
`windows-latest` runner. Since d9894fb (table above) this adds decision
25's cleanup switched on, the shipped build without wgpu (decision 26),
opt-in history (decision 19) and uninstalling an app (decision 27). Run
49228333412 (commit 95812ce, history but not uninstall) gave 6,872,576
bytes as shipped.

| Build | `mopper.exe` bytes | MiB | Change from d9894fb |
|---|---|---|---|
| 4bcba11 as shipped, OpenGL only, `panic = "unwind"` | 6,998,528 | 6.67 | +215,040 |
| 4bcba11, OpenGL only, `panic = "abort"` | 5,774,848 | 5.51 | +143,872 |
| 4bcba11 with wgpu, `panic = "unwind"` (the experiment build) | 13,208,576 | 12.60 | +213,504 |
| 4bcba11 with wgpu, `panic = "abort"` | 10,360,320 | 9.88 | +143,872 |

- Uninstalling cost about 123 KiB (6,872,576 → 6,998,528 bytes); everything
  from d9894fb to 95812ce, history included, about 87 KiB. The shipped `.exe` is 6.7 MiB, under the < 10 MB
  target; the zipped download (`Mopper-windows`) is 3,192,540 bytes.

### 2026-12-05 test, round 2: adaptive pace (owner's AIO)

| Run | Mode | Pace (full / input / writes / forced) | C: walk |
|---|---|---|---|
| 1, 2, 7 | adaptive, hands off | 0.3–1.8 / 0 / 19–37 / 0 s | 36.1, 20.0, 30.4 s |
| 3 | background | 0 / 0 / 0 / 26.1 s | 24.8 s |
| 4 | normal | 15.2 / 0 / 0 / 0 s | **14.5 s** |
| 5 | adaptive, owner typing | 0 / 35.0 / 0 / 0 s | 33.8 s |
| 6 | adaptive, 2 GB written by another program | 8.9 / 0 / 32.5 / 0 s | 40.5 s |

- **Input detection works**: run 5 slowed for the whole scan; the owner said
  "felt smooth, no lag while typing" and saw the status line in the window.
- **Bug, fixed**: the write detector read whole-disk writes, which the scan
  itself raises (561/s at rest, 3,700–4,700/s while scanning, no program to
  blame), so hands-off scans spent 90–98% of the time slowed. It now sums
  writes per program without Mopper and System.
- **Bug, fixed**: `--report` over several drives showed 0 files for C:,
  because it read the shared counters after the next drive had reset them.
  Counts now travel with the "drive done" event. The window was not affected.
- Normal priority again cost nothing measurable (probe p95 1.59 ms against a
  1.54 ms baseline, no stalls).

### Inspected-folder top-five tracking (2026-12-19, Linux release benchmark)

Measured on a 50,000-file flat directory in a Linux dev container (release build,
median of 5 warm runs, counting allocator via `--features heap-stats`):

| Operation (50,000 flat files) | Median latency | Heap allocations | Bytes allocated |
|---|---|---|---|
| `open_inspect` before (two-pass `walk` + unbounded `top_direct_files`) | 264.93 ms | 250,022 | 7,794,385 |
| `open_inspect` after (single-pass `walk_with_top_files`, bounded `TopFiles`) | **123.80 ms** (2.14× faster) | **100,053** (-60.0%) | **1,450,939** (-81.4%) |
| `top_direct_files` before (subfolder navigation, unbounded sort + truncate) | 138.55 ms | 150,018 | 6,344,278 |
| `top_direct_files` after (subfolder navigation, bounded `TopFiles`) | **123.04 ms** (1.13× faster) | **100,052** (-33.3%) | **1,450,934** (-77.1%) |

- The remaining ~100,000 allocations per single pass on Linux come from
  `std::fs::read_dir` itself; on Windows `FindFirstFileExW` avoids per-file
  allocations altogether.

