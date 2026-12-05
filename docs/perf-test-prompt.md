# Performance test prompt (for Claude Code on the owner's Windows PC)

Paste everything below the line into Claude Code running on the Windows PC.
It measures how Mopper's scan affects the PC and writes a `summary.md` to
paste back into the Mopper development session. Takes about 30–60 minutes,
mostly waiting.

---

You are helping test **Mopper**, a read-only Windows disk scanner, on this PC.
The developers need hard numbers on two questions:

1. How much does Mopper's scan slow this PC down (disk latency, stalls)?
2. How fast is the scan, and does its adaptive pacing work? By default
   Mopper scans at normal priority and slows down (Windows background mode)
   while the user types or clicks, or while another app writes more than
   20 MB/s to disk. Each report has a `Pace:` line with the seconds spent in
   each state.

Measure; don't fix. Write a short, accurate report. Say "not measured" rather
than guess.

## Rules

- **Measure only.** Do not stop, pause, kill or reprioritise any process you
  did not start, change any setting, install anything, or run as
  administrator. If something needs any of that, skip it and say so.
- Delete nothing, except the step 6 test file you create yourself. All output
  goes in a **new** folder:
  `%USERPROFILE%\Desktop\mopper-perf-<yyyyMMdd-HHmm>`.
- You may stop a `mopper.exe` process only if *you* started it in this test.
- Use PowerShell. Keep your own measuring overhead small (sample once a
  second; do not use `Get-Counter` on every process).
- Privacy: `summary.md` must not contain the username, file paths inside the
  user's profile, or the list of findings. Totals are fine.

## 1. Find Mopper

- Look for `mopper.exe` in `%USERPROFILE%\Downloads` (it may be inside an
  extracted `Mopper-windows` folder). If there are several or none, ask the
  user for the path.
- Check that it's the build with test settings: run
  `mopper.exe --report <new file in the output folder>` with `MOPPER_DRIVES`
  set to a letter that doesn't exist (e.g. `Q`), so that only caches and
  leftovers are scanned. The report must contain a line starting `Pace:`.
  If it doesn't, stop and tell the user to download the newest
  `Mopper-windows` artifact from the CI run they were given.
- If `mopper.exe` is already running, ask the user to close it. Don't kill it.

`--report` never overwrites a file; always give it a new file name.

## 2. Record the system (`system.txt`)

- Windows edition, version and build. CPU model, cores/threads. Total RAM.
- Every physical disk: `Get-PhysicalDisk` (FriendlyName, MediaType, BusType,
  Size, HealthStatus). Which disk holds C:.
- Volumes: letter, file system, size, free (`Get-Volume`).
- Power: on AC or battery (`Win32_Battery`), active power plan
  (`powercfg /getactivescheme`; reading it is fine).
- Defender real-time protection on or off (`Get-MpComputerStatus`; if it
  fails, write "not readable").
- Uptime, and the 10 processes using the most memory.
- `fsutil behavior query disablelastaccess` (whether Windows updates folders'
  last-access time when they're read). If it needs admin, write "needs admin".

## 3. Instruments (run for the whole test, 1 sample per second)

Write each to its own CSV with a timestamp column. Start them as background
jobs and stop them at the end.

**System sampler (`system.csv`)** with `Get-Counter`:
- `\Processor(_Total)\% Processor Time`
- `\Memory\Available MBytes`, `\Memory\% Committed Bytes In Use`,
  `\Memory\Pages/sec`, `\Memory\Page Reads/sec`
- `\PhysicalDisk(_Total)\% Idle Time`, `\PhysicalDisk(_Total)\Avg. Disk Queue Length`,
  `\PhysicalDisk(_Total)\Disk Reads/sec`, `\PhysicalDisk(_Total)\Disk Writes/sec`,
  `\PhysicalDisk(_Total)\Disk Bytes/sec`, `\PhysicalDisk(_Total)\Avg. Disk sec/Read`,
  `\PhysicalDisk(_Total)\Avg. Disk sec/Write`

**Mopper sampler (`mopper.csv`)**: each second, if a `mopper` process exists,
read `Win32_PerfFormattedData_PerfProc_Process` where Name like `mopper%`:
PercentProcessorTime (per core, can exceed 100), IOReadOperationsPersec,
IOOtherOperationsPersec (directory listing shows up here),
IOReadBytesPersec, WorkingSetPrivate, ThreadCount, PageFaultsPersec.

**Who else uses the disk (`top-io.csv`)**: every 5 s, the 5 processes with
the highest `IODataBytesPersec` from the same WMI class (skip `_Total` and
`Idle`).

**Responsiveness probe (`probe.csv`)**: a normal-priority PowerShell job that
stands in for "the user doing something":
- *Timer stalls:* sleep 50 ms in a loop and measure the real elapsed time with
  a `Stopwatch`. Each second, log the worst overrun in ms.
- *Disk read latency:* pick one large existing file on C: you can read (e.g.
  the largest readable file under `C:\Windows\System32`, ≥ 50 MB; record its
  size, not its path, in the summary). Every 2 s, open it with
  `[System.IO.FileOptions]0x20000000` (no buffering, so the cache can't hide
  the disk), seek to a random 4096-aligned offset, read 64 KB, and log the
  time in ms. Open read-only with `FileShare.ReadWrite`.

Mark each test phase (start/end, name) in `phases.csv`, so the CSVs can be cut
by phase.

## 4. Test plan

**Before you start:** sample for 30 s. If disk idle time averages under 50%,
tell the user which processes are using the disk (from `top-io.csv`) and ask
whether to wait for them to finish (e.g. an Office update) or go ahead. Note
the answer.

Then, with 30 s of idle between steps:

| Step | What | Environment |
|---|---|---|
| A | Baseline, Mopper not running | 60 s |
| 1 | `mopper.exe --report run1.txt`, nobody touching the PC | `MOPPER_DRIVES=C` |
| 2 | same again | `MOPPER_DRIVES=C` |
| 3 | always background (the old default) | `MOPPER_DRIVES=C`, `MOPPER_PRIORITY=background` |
| 4 | always normal | `MOPPER_DRIVES=C`, `MOPPER_PRIORITY=normal` |
| 5 | adaptive while the user types | `MOPPER_DRIVES=C` |
| 6 | adaptive while another program writes to disk (optional) | `MOPPER_DRIVES=C` |
| 7 | adaptive, nobody touching the PC (checks drift) | `MOPPER_DRIVES=C` |
| G | The window, used normally | no variables |

- Steps 1–4 and 7: ask the user not to touch the keyboard or mouse until
  the run ends (any input makes Mopper slow down on purpose). Tell them when
  they can use the PC again.
- **Step 5:** ask the user to open Notepad and type continuously (anything,
  don't save) from the moment you start the run until you say stop. Record
  the user's impression in a sentence.
- **Step 6 (ask the user first; skip if they decline):** start Mopper, and
  while it scans write one 2 GB file of zeros *inside the output folder* in
  4 MB chunks as fast as the disk allows, then delete that file. This is the
  only file you may create outside the CSVs and reports, and you must delete
  it. Record its write rate.
- Set the variables only for the Mopper process (e.g. `Start-Process` from a
  child scope, or `$env:` set and cleared around the call), and
  confirm from each report's `Settings:` line that they took effect.
- Give each run 10 minutes. If one is still going, stop that `mopper.exe`
  (you started it), mark the run "stopped at 10 min", and continue.
- **Step G:** start `mopper.exe` with no variables. Ask the user to use the PC
  normally for 2 minutes (type, switch browser tabs), then to rate how laggy
  it felt from 1 (smooth) to 5 (unusable), say what lagged, and save a
  screenshot of the Mopper window into the output folder. Then ask the user to
  close Mopper. Record the rating and comments word for word.
- If the user says the PC is unusable at any point, stop the Mopper process
  you started, note the time, and continue with the next step.

## 5. `summary.md`

Under 300 lines, plain text and tables, in this order:

1. **System:** one short block from `system.txt` (CPU, RAM, the C: disk's model,
   MediaType and BusType, C: size and free space, AC or battery, power plan,
   Defender on or off).
2. **Background load:** what else used the disk during the test (top
   processes from `top-io.csv`, with MB/s), and what the user chose at the
   start.
3. **Results table**, one row per step (A, 1–7, G):
   settings (threads, priority) · the `Pace:` line's seconds (full speed /
   input / disk writes / forced background) and switches · wall time · C: walk time · files on C: ·
   files per second · Mopper CPU avg · Mopper private memory peak · Mopper IO
   ops/s (read + other) avg and max · disk idle % avg and min · disk queue avg
   and max · Avg. Disk sec/Read avg and 95th percentile (ms) · probe read
   latency median / 95th percentile / max (ms) · timer stalls over 100 ms
   (count) and worst stall (ms) · available memory min (MB) · hard page reads/s
   avg.
4. **For each report:** the header lines up to and including the timeline,
   copied exactly. Leave out the findings lists.
5. **The user's rating and comments** from steps 5 and G. In step G, also
   ask whether the status line showed "going slower while you use the PC"
   while they worked, and record the answer.
6. **Observations:** at most 8 bullets, each tied to a number in the table
   (e.g. "probe latency p95 went from 3 ms at baseline to 180 ms in run 1 and
   12 ms in run 4"). Say clearly what you could not measure.

Then tell the user: paste the contents of `summary.md` into the Mopper
development session. Keep the folder; the developers may ask for a CSV.
