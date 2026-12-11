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

## A package over 1 GiB (NVIDIA) could not be backed up, with a misleading message (2026-12-12)
- Symptom: for the NVIDIA display driver (`oem127.inf`, `nv_dispi.inf`, 2.94 GB in the driver store, 218 files) every backup attempt copied about
  1 GB first and then showed "Пакет текущего драйвера не прошёл проверку файлов, класса, аппаратного ID или версии. Копия не сохранена."
- Cause: `backup_current` inspects the driver-store INF, which copies payload files into `packages/inspect-*` until `MAX_DIRECT_PAYLOAD` (1 GiB) is
  used up; the size error becomes an `unsupported_layout` issue and the backup check reports it as a failed verification. A backup is required before an
  update, so a device whose package is over 1 GiB cannot be updated through the app at all.
- Fix: `backup_preflight` (`installation.rs`) sums the package folder first and refuses a folder over 1 GiB (`too_large`: "Пакет драйвера занимает N МБ;
  копии больше 1024 МБ не поддерживаются.") or a disk with less than two copies plus 1 GiB free (`no_space`), before any copy; the single-device path and
  the batch share it. The limit itself is unchanged (raising it is a roadmap item, see `docs/roadmap.md` 1.4.0).
- Verified: unit test `backup_space_rule_table` for the limit and the space rule; the folder size and free-space readers by `folder_size_sums_nested_files`.
  The measurement (50 devices, 45 packages, 2.94 GB NVIDIA) was read-only on 2026-12-11. The host run of the batch needs the owner's consent (see `development.md`).

## Most third-party drivers cannot be backed up, so they cannot be updated either (2026-12-12, open)
- Symptom: the host test of "Сохранить все драйверы" (owner-approved, a tempdir copy) saved 19 of 50 devices on the owner's PC; 30 failed
  with "Пакет текущего драйвера не прошёл проверку файлов, класса, аппаратного ID или версии", 1 was over 1 GiB (NVIDIA). A backup is required
  before an update, so these devices cannot be updated through the app at all.
- Causes (temporary diagnostic print in `backup_current`, not committed): 26 devices get `unsupported_layout` from `inf::Inf::layout`, which
  rejects any INF with `Include`/`Needs`/`CopyINF`/`CopyFilesOnly`, an empty copy section, or a copied file missing from `SourceDisksFiles`
  (common: HID drivers include `input.inf`, audio drivers `ks.inf`/`wdmaudio.inf`); 4 AMD devices are bound through a compatible id while the
  backup check requires a hardware-id candidate.
- Fix: roadmap 1.4.0 item 4 (dev cycle with a Fable critic: package verification and binding are touched).

## Deleting a backup copy that another program holds open (2026-12-12, behaviour, handled)
- Symptom (expected by the plan, checked by `delete_never_leaves_a_listed_half_copy`): a file inside `backup-<id>` open without delete sharing.
- What Windows does: `std::fs::rename(backup-<id>, .deleting-<id>)` fails with "Отказано в доступе" (os error 5) and nothing moves. So the delete
  refuses as a whole ("Копия используется другой программой или недоступна … Копия не удалена.") and the copy stays complete and listed; a
  half-deleted copy cannot appear through this path. If a rename ever succeeds and `remove_dir_all` then fails, the copy is already unlisted and the
  folder `.deleting-<id>` is removed by the next sole start (`leftovers`).
- Also verified: `remove_dir_all` removes a junction inside a copy as a link and leaves its target intact (`delete_does_not_follow_junctions_inside`).
