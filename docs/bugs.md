# Bugs and pitfalls

Verified ones only: symptom -> cause -> fix -> how it was verified. Codex-era fixes are in `git log` (titles name the fix and the version).

## dev.ps1 failed on the first cargo line under Windows PowerShell 5.1 (2026-12-11)
- Symptom: `.\dev.ps1 Test *> log` stopped at once with `NativeCommandError` on "Compiling proc-macro2".
- Cause: the script ran with `$ErrorActionPreference = 'Stop'`; PowerShell 5.1 turns redirected native stderr into error records, so cargo's progress
  on stderr became a terminating error. CI uses `pwsh` 7 and never saw it; agents always redirect output.
- Fix: `$ErrorActionPreference = 'Continue'` before the cargo calls; exit codes were already checked with `$LASTEXITCODE`.
- Verified: `.\dev.ps1 Clippy *> log` and `.\dev.ps1 Test *> log` under 5.1 pass, and a clippy error is reported as "Cargo Clippy failed (101)".

## The repo moved from D:\codex\updater (2026-12-11)
- The user PATH held `D:\codex\updater\.local\.dotnet\tools` and `D:\codex\updater\migration\.local\.dotnet\tools`, which no longer exist;
  removed on 2026-12-11 (18 -> 16 entries, value kept as `REG_EXPAND_SZ`).
- `.local/rust-target` was built at the old path: the first build here recompiled everything (~1 min).

## A real restore point leaves a volume snapshot device behind (2026-12-11)
- Symptom: the sandbox test `installs_and_rolls_back_a_single_virtual_device` with a restore point passed every step, then failed on
  "Virtual OEM fixture was not removed": the binding map had one more device than the baseline, `STORAGE\VOLUMESNAPSHOT\HARDDISKVOLUMESNAPSHOT1`
  (`volsnap.inf`).
- Cause: `SRSetRestorePointW` makes a VSS snapshot; Windows adds that volume snapshot device and keeps it. It is not a driver binding the app changed.
- Fix: `bindings()` in `binding_sandbox.rs` skips instance ids starting with `STORAGE\VOLUMESNAPSHOT\` (a `// shortcut:` comment explains it). The
  comparison of every other device is unchanged.
- Verified: the same sandbox run, which printed `Restore point before restore: Some(RestorePoint { outcome: Created, sequence: Some(2), ... })` and
  `Restore point before update: Some(RestorePoint { outcome: Skipped, sequence: Some(2), ... })` before the failure, passes after the filter.

## dev.ps1 left empty CARGO_TARGET_DIR behind; the next cargo call failed (2026-12-11)
- Symptom: CI's `cargo fmt --check` right after `./dev.ps1 Clippy` printed the cargo fmt help and
  "the target directory is set to an empty string in the `CARGO_TARGET_DIR` environment variable".
- Cause: `dev.ps1` restores each variable to its previous value; for a variable that did not exist, `$null` reaches
  `[Environment]::SetEnvironmentVariable` as `""` (PowerShell's string conversion), which leaves an empty variable instead of removing it.
- Fix: pass `[NullString]::Value` when the previous value was `$null`.
- Verified: after `.\dev.ps1 Check` under Windows PowerShell 5.1, `Test-Path Env:CARGO_TARGET_DIR` and `Env:NUGET_SCRATCH` are `False`, `TEMP` is restored.

## The UI test never attached on GitHub runners (2026-12-11)
- Symptom: `node tests/queue-webview.mjs` failed in CI with `No application WebView` after 30 s (90 s too); passed locally.
- Cause (from the test's new diagnostics): the WebView2 runtime 158 on the runner started the browser without `--remote-debugging-port`;
  `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` was ignored there, only wry's own arguments were used.
- Fix: debug builds pass that variable explicitly through `additional_browser_args`, after wry's default arguments (`main.rs`).
  Release builds are unchanged.
- Verified: CI run 48834639423 on `claude/updater-dev` passed every step, the UI test included.

## TestUpgrade never clicked the update dialog under Windows PowerShell 5.1 (2026-12-11)
- Symptom: `.\dev.ps1 TestUpgrade` first failed to parse (`Missing ')' in method call` on the Cyrillic line), then reported
  "did not offer", then `GetCurrentPattern ... Unsupported Pattern`, although the dialog was on screen within 5 s.
- Causes: the script was UTF-8 without a BOM, which Windows PowerShell 5.1 reads as ANSI (Codex ran it under pwsh 7); the dialog title is the
  window's own UIA name, not a descendant, on Windows 11 26300; the .NET Framework UIA client offers no InvokePattern on Win32 dialog buttons.
- Fix: a UTF-8 BOM, the title checked on the window, and the "Да" button pressed with `BM_CLICK` sent to its window handle.
- Verified: `TestUpgrade` from the public 0.2.0, 0.7.0, 0.8.1 and 1.2.4 to the public 1.2.5 passed. Any new `.ps1` with non-ASCII text needs a BOM.
