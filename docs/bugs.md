# Bugs and pitfalls

Verified ones only: symptom -> cause -> fix -> how it was verified. Codex-era fixes are in `git log` (titles name the fix and the version).

## dev.ps1 failed on the first cargo line under Windows PowerShell 5.1 (2026-12-11)
- Symptom: `.\dev.ps1 Test *> log` stopped at once with `NativeCommandError` on "Compiling proc-macro2".
- Cause: the script ran with `$ErrorActionPreference = 'Stop'`; PowerShell 5.1 turns redirected native stderr into error records, so cargo's progress
  on stderr became a terminating error. CI uses `pwsh` 7 and never saw it; agents always redirect output.
- Fix: `$ErrorActionPreference = 'Continue'` before the cargo calls; exit codes were already checked with `$LASTEXITCODE`.
- Verified: `.\dev.ps1 Clippy *> log` and `.\dev.ps1 Test *> log` under 5.1 pass, and a clippy error is reported as "Cargo Clippy failed (101)".

## The repo moved from D:\codex\updater (2026-12-11)
- The user PATH still holds `D:\codex\updater\.local\.dotnet\tools` and `D:\codex\updater\migration\.local\.dotnet\tools`; they no longer exist.
- `.local/rust-target` was built at the old path: the first build here recompiled everything (~1 min).
