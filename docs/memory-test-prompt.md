# Memory test prompt (for Claude Code on the owner's Windows PC)

Paste everything below the line into Claude Code on the Windows PC, after the
performance test. It takes about 15 minutes. It compares how much memory
Mopper's window uses with each way of drawing it.

Why: on 2026-12-05 the window used 113 MB against 28 MB without a window.
Mopper's own data in window mode is about 4 MB (measured with
`--features heap-stats`), so nearly all of it is the graphics driver. This
test finds the lightest renderer.

---

You are measuring the memory of **Mopper**, a read-only Windows disk scanner,
on this PC. Measure only; don't fix anything.

## Rules

- Do not stop, change or reprioritise anything you did not start. No admin
  rights, no installs, no setting changes. You may stop `mopper.exe`
  processes that you started.
- Write only into a new folder `%USERPROFILE%\Desktop\mopper-mem-<yyyyMMdd-HHmm>`.
- Privacy: `summary.md` has no username and no paths inside the user profile.

## 1. Find Mopper

You need two copies of `mopper.exe` from the same CI run (look in
`%USERPROFILE%\Downloads`; ask the user if unsure): the shipped one from the
*Mopper-windows* download (OpenGL only), and the one from the
*Mopper-windows-wgpu-experiment* download (the same program with the wgpu
renderer built in). Use the shipped one for variants 0, 1 and 5 and the
experiment one for 2, 3, 4 and 6. The shipped one ignores `MOPPER_RENDERER`.
If any `mopper.exe` is running, ask the user to close it.

## 2. Variants

Every variant runs with `MOPPER_DRIVES=Q` (no such drive, so Mopper finds
caches and leftovers but walks no drive, and memory reflects the renderer).
Set variables only for the Mopper process.

| # | Variant | Extra variables |
|---|---|---|
| 0 | no window | run `mopper.exe --report <new file>` instead of the window |
| 1 | OpenGL (today's default) | none |
| 2 | Direct3D 12 | `MOPPER_RENDERER=wgpu`, `WGPU_BACKEND=dx12` |
| 3 | Vulkan | `MOPPER_RENDERER=wgpu`, `WGPU_BACKEND=vulkan` |
| 4 | Direct3D 12 on the CPU (WARP) | `MOPPER_RENDERER=wgpu`, `WGPU_BACKEND=dx12`, `MOPPER_ADAPTER=cpu` |
| 5 | OpenGL, full scan | no `MOPPER_DRIVES`, no other variables |
| 6 | the lightest of 2–4, full scan | that variant's variables, no `MOPPER_DRIVES` |

For each window variant:

1. Start it. Ask the user not to touch the PC. If the process exits within
   10 s, or the window is blank, record that (the variant failed) and go on.
2. Wait 20 s, then sample once a second for 20 s (for 5 and 6: wait until the
   header says the last drive is done, then sample).
3. Ask the user to scroll the list up and down for 5 s and open one row,
   while you keep sampling for 10 s more ("active").
4. Take a screenshot of the window into the folder (any method that doesn't
   change system settings; or ask the user to press Win+Shift+S and save it).
5. Stop the process you started. Wait 10 s before the next variant.

Samples, from `Win32_PerfFormattedData_PerfProc_Process` (Name like
`mopper%`): WorkingSetPrivate, PrivateBytes, WorkingSet, ThreadCount,
PercentProcessorTime. And from `Get-Counter '\GPU Process Memory(pid_<PID>*)\Dedicated Usage'`
and `...\Shared Usage` (sum the instances). If the GPU counters don't exist,
write "not available".

## 3. `summary.md`

1. PC: CPU, RAM, GPU name(s) and driver version (`Win32_VideoController`),
   Windows build.
2. A table, one row per variant: started OK (yes/no) · private working set MB
   (idle median, active max) · private bytes MB (idle median) · working set MB
   · GPU dedicated / shared MB · threads · CPU % idle median · what the
   screenshot showed (looks normal / blank / wrong).
3. Both `.exe` file sizes.
4. Up to 5 observations tied to numbers. Say what you couldn't measure.

Then tell the user to paste `summary.md` into the Mopper development session.
