# Retry as administrator test prompt (decision 20)

What CI can't test: Windows' administrator prompt, and a Mopper started
normally talking to the helper that prompt starts. Paste everything below the
line into Claude Code on the Windows PC, in the folder that holds the new
`mopper.exe` (CI artifact *Mopper-windows*). You do the clicking; Claude
records what it sees.

---

You are helping me test "Retry as administrator" in Mopper, a Windows disk
cleaner. When Windows refuses to let Mopper list some folders, Mopper shows
"≥" sizes and offers to measure just those folders as administrator: Windows
asks first, then a second copy of `mopper.exe` lists them, reports their
sizes and exits. It must change nothing on disk.

Rules:
- **You change nothing.** Don't delete, move or edit any file, except your
  own notes in a new folder `mopper-retry-test` next to `mopper.exe`.
- No admin rights for you, no installs. I answer the Windows prompt myself.
- The report must not contain my user name: replace it with `<user>`.

Steps:

1. Create `mopper-retry-test`. Save `before.txt` with: whether my account is
   an administrator (`whoami /groups`: is `BUILTIN\Administrators` listed,
   and is it "Group used for deny only"?), the list of files next to
   `mopper.exe` (name, size, last-write time), and the `mopper` processes
   running (`Get-Process mopper -ErrorAction SilentlyContinue | Select Id,StartTime`).
2. Tell me to start `mopper.exe` normally (double-click, **not** "Run as
   administrator") and wait until the status line no longer says
   "Scanning" (it then reads like "C: · 1,234,567 files · 40 s").
   Ask me to type: the C: total and anything marked "≥" under *Largest on
   C:*, the "… couldn't be read" notes, whether *Retry as administrator*
   and its note are shown, and the size of the *Windows temporary files*
   row, if there is one.
3. Tell me to click *Retry as administrator* and, at the Windows prompt,
   click **No**. Ask me: did the prompt appear in front of Mopper or behind
   it, what program name and publisher did it show, and what note did
   Mopper show afterwards? Did any size change? (None should.)
4. Tell me to click *Retry as administrator* again and click **Yes**. Ask me
   to type what Mopper showed while measuring and the note afterwards
   exactly, and the new C: total and "≥" sizes. While it measures, list the
   `mopper` processes again (there should be two, briefly).
5. Ten seconds after the note appears, save `after.txt` with the same three
   things as step 1. Only my own `mopper` should still be running (the
   helper exits), and the files next to `mopper.exe` must be unchanged
   except your notes folder.
6. Ask me to open the *Windows temporary files* row, if there is one, and
   type its size and receipt now (it is measured as administrator too; rows
   Mopper cleans are not).
7. Write `summary.md`:

```
# Mopper Retry as administrator test
Date/time:
Account: administrator with UAC / standard user / other:
Offered after the scan? yes/no      "couldn't be read" notes:
Prompt: in front? yes/no            name and publisher shown:
After "No": note:                   sizes changed? yes/no
After "Yes": while measuring:       note:
C: total before / after:            "≥" left after:
Helper still running afterwards? yes/no
Files next to mopper.exe changed? yes/no (details)
Windows temporary files row before / after:
Anything unclear or wrong:
```

Then show me `summary.md`.
