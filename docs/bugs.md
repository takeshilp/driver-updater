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

## Most third-party drivers could not be backed up, so they could not be updated either (2026-12-12, fixed in 1.4.0 item 4)
- Symptom: the host test of "Сохранить все драйверы" (owner-approved, a tempdir copy) saved 19 of 50 devices on the owner's PC; 30 failed
  with "Пакет текущего драйвера не прошёл проверку файлов, класса, аппаратного ID или версии", 1 was over 1 GiB (NVIDIA). A backup is required
  before an update, so these devices could not be updated through the app at all.
- Causes: 26 devices got `unsupported_layout` from `inf::Inf::layout`, which walked **every** section of the INF and refused `Include`/`Needs`
  (HID drivers include `input.inf`, audio drivers `ks.inf`/`wdmaudio.inf`, UMDF drivers `wudfrd.inf`), an empty or undefined copy section
  (`amdfendr.inf`), and a copied file missing from `SourceDisksFiles` (Win9x/IA64/ARM64 sections of `ch341ser.inf`, `logi_*`), and demanded every
  `SourceDisksFiles` entry on disk (the store keeps only the files this architecture copies: CH340 lacks `CH341SER.SYS`, `nvvad` lacks `nvvad32v.sys`).
  4 AMD devices (+1 Razer) are bound through a compatible id (`DEVPKEY_Device_MatchingDeviceId` is one of the compatible ids) while the backup,
  restore, elevated child and reconcile checks all required a hardware-id candidate.
- Fix, layouts (`packages/inf.rs`): only sections Windows runs here count (the install sections `models()` resolves, `ClassInstall32`, their
  `.CoInstallers/.HW/.Services/.Interfaces/.Wdf/.Components/.Software/.Filters` and the install-interface sections of `AddInterface` field 3).
  `Include` must name a regular file `%windir%\INF\<name>` that `SetupVerifyInfFileW` scores `SIGNERSCORE_INBOX`; `Needs` must name a section of
  an included INF and must not be defined in the INF itself (Windows merges same-named sections, which would hide copied files); an empty copy
  section is fine, an undefined one is not; `CopyINF`/`CopyFilesOnly` stay refused. `Layout.optional` holds the `SourceDisksFiles` entries no
  reachable section copies: verified against the catalog when present, skipped when absent. For a package whose listed files are all present
  the evidence (`driver.files`) is identical to before, so old backups, bundles and journal fingerprints still verify. A backup also refuses a store
  folder holding a catalog-signed file the evidence lacks (`has_unlisted_signed_file`), so a file Windows staged by a mechanism the walk does not
  see is detected instead of silently dropped from the copy.
- Fix, compatible ids: `installation::binds` accepts a hardware candidate or a candidate whose matched id equals the device's
  `matching_device_id`. The backup manifest records it (`matchingDeviceId`, schema 2 unchanged; older copies read as `None` and bind by hardware id
  only), `inspect_recovery_package` and `history::matches_driver` use `binds`. The elevated child accepts a compatible binding only when
  `SetupCopyOEMInfW` reported the package already in the driver store (`StagedOem::existing`), so the manifest cannot bring a new package of
  another vendor in through a generic compatible id; after the package was deleted the restore is refused ("... её пакета уже нет в хранилище Windows").
  `preview` still blocks an **update** matched only by a compatible id.
- Known limits: an update package listing other-architecture files in `SourceDisksFiles` (a CH340 CAB with `CH341SER.SYS`) is now inspected, but
  `apply()` refuses the staged copy because Windows drops those files and the fingerprint differs (before: refused at inspection). The installed
  CH340 driver on the owner's PC is still not backed up, for another reason: its `CH341SER.CAT` fails `WinVerifyTrust` with 0x800B0100 (no
  signature), so `catalog_untrusted` refuses it, as it should. `CopyINF` packages (only the NVIDIA display driver here, over 1 GiB anyway) are still refused.
- Sandbox test pitfall (found by the first sandbox run of `restores_an_include_package_bound_by_a_compatible_id`): symptom, `exercise_oem_update`
  failed `assert_eq!(after, before)` with one extra device, `ROOT\STEAMSTREAMINGSPEAKERS\0000` bound to the speakers package (71 entries against 70),
  everything else equal. Cause: the real Steam INFs carry `[DeviceInstall32] AddDevice = ROOT\SteamStreaming...\0000,,...`, so installing the
  package makes Windows create that root device; it is the package's effect, not a binding change by the app. Fix (test only, no product check
  changed): `exercise_oem_update` takes the instance ids to leave out of its comparisons (`added`, read from the fixture INFs' `AddDevice` lines by
  `added_devices`, no wildcard), prints each one it saw, and the include test removes them (`remove_devices`) before the microphone package is
  uninstalled and again at the end, then compares the whole device map exactly. The old tests pass `&[]` and keep their exact comparison.
- Second sandbox pitfall: the negative step (restore the compatible-id copy after its package left the store) hung until the 480 s timeout. The
  child refused correctly but showed its MB_OK error box ("Изменение драйвера"), which nothing answered, so `wait` never returned; a window dump
  showed the box open for the whole run, and `approve_with_point_watch` did not close it either (it skips the confirmation's HWND and presses only
  IDNO/IDOK). Fix (test only): `dismiss_error_box` waits for a dialog of the child without a Yes button, reads its text (control 0xFFFF), presses
  IDOK or IDCANCEL; the test now also asserts the text says the package is gone from the store.
- Verified in Windows Sandbox (`.\dev.ps1 TestBinding -IncludeFixture .local/include-oem-fixture`, session
  `sandbox-binding-3d577c0339f34ab18f6554efb69f01a0`, 2026-12-12): compatible-id binding with problem code 0, offline set and bundle, OEM update
  8.33.15.17 -> 17.56.13.764 and rollback, compatible-id restore of the Include package, the refusal after the package left the store, and every
  other device binding unchanged.
- Verified: unit tests in `packages/inf.rs` (one per rule, fixtures in `src-tauri/fixtures/inf/` from real signed INFs), `packages.rs`
  (optional files: full path list equal to the old evidence when all are present), `installation.rs` (`binds` table, manifest without the key,
  completeness guard). Read-only probe on this PC (layout only, no catalog check): of the 131 `oemN.inf` in `C:\Windows\INF`, 124 lay out as supported; the
  other 7 are `oem127` (`CopyINF`), `oem68` (includes its own INF) and `oem17/41/53/55/84`, which fail on a `\x64` source subdirectory (an error
  the old code had too; whether a present device uses them was not checked). Host batch run (owner-approved,
  2026-12-12): 50 devices, 48 saved (was 19), 1 too large (NVIDIA display, 2.94 GB), 1 failed (CH340, untrusted catalog, see above), existing
  copies untouched. The sandbox test `restores_an_include_package_bound_by_a_compatible_id` is run by the dispatcher (see `development.md`).

## Deleting a backup copy that another program holds open (2026-12-12, behaviour, handled)
- Symptom (expected by the plan, checked by `delete_never_leaves_a_listed_half_copy`): a file inside `backup-<id>` open without delete sharing.
- What Windows does: `std::fs::rename(backup-<id>, .deleting-<id>)` fails with "Отказано в доступе" (os error 5) and nothing moves. So the delete
  refuses as a whole ("Копия используется другой программой или недоступна … Копия не удалена.") and the copy stays complete and listed; a
  half-deleted copy cannot appear through this path. If a rename ever succeeds and `remove_dir_all` then fails, the copy is already unlisted and the
  folder `.deleting-<id>` is removed by the next sole start (`leftovers`).
- Also verified: `remove_dir_all` removes a junction inside a copy as a link and leaves its target intact (`delete_does_not_follow_junctions_inside`).

## Install steps were numbered 1, 2, 1, 2 in the package report (2026-12-12, fixed in the 1.5.0 redesign slice 4)
- Symptom: in «Пакеты» the steps «Резервная копия…» and «Установка» showed 1 and 2 after «Проверка пакета» 1 and «План установки» 2.
- Cause: `container-type: inline-size` on `.plan-result` (added for a container query) turns on style containment, and style containment
  scopes CSS counters: the `step` counter restarted inside the container.
- Fix: the container moved to a new wrapper `.plan-compare` that holds only the version comparison, with no steps inside.
- Verified: `testSections` checks that no ancestor of a `.step` up to `#package-details` resets the counter or has `container-type` or
  `contain: style|strict|content`, and expects 1, 2, 3, 4; with the bug put back it reported `1, 2, restarted, restarted`. Note: Chromium's
  `getComputedStyle(h3, "::before").content` returns `counter(step)`, not the number, so the test cannot read the numbers directly.

## The UI test timed out at random places: an overlay hook crashed WebView2 (2026-12-12, machine issue, not fixed)
- Symptom: some runs failed with "WebView Runtime.evaluate timed out", even on trivial synchronous expressions, at different steps (often
  ~2.5 s after the first window of the two-window test was killed). Reruns passed. Failures come in bursts: 8 of 46 runs on one tree, then 0 of
  55 on the next, with no code link.
- Cause: RivaTuner Statistics Server 7.3.5 (shipped with MSI Afterburner, running on the dev machine) injects `RTSSHooks64.dll` into
  `msedgewebview2.exe`; its DXGI hook reads an unloaded `dxgi.dll` and crashes the WebView2 browser process (0xc0000005). The CDP socket closes.
  Every failing run left `webview\EBWebView\Crashpad\watson_metadata` with `ModuleName=RTSSHooks64.dll; ProcessType=browser`; passing runs left
  none (13 minidumps, one signature).
- What did not help: `--disable-gpu` in `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`. A first series passed 30 of 30, but an alternating A/B run
  gave 1 of 25 failures with it and 0 of 25 without; the flag was removed again.
- What the test does now: a command on a closed CDP socket fails at once with "WebView2 closed its debugging socket …" instead of a 10 s timeout.
  On this machine such a failure is the overlay crash; rerun.
- Real fix (owner's machine, not tried): an RTSS profile for `msedgewebview2.exe` with detection level None, or close RTSS during test runs.
- Open: the app itself may hit the same crash for a user running RTSS; not checked with a visible window or a normal close.

## The title bar could start above the screen when the window did not fit (2026-12-12, fixed in the 1.5.0 redesign slice 5, not reproduced)
- Symptom (derived, not seen on a real screen): at 150 % scaling on a 1920x1080 screen the logical work area is 1280x672 (1366x720 at 100 % on a
  1366x768 screen), smaller than the 1180x800 window; the window opened with a negative top, so the 38 px custom title bar, the only drag region,
  was off screen.
- Cause: tauri-runtime-wry 2.12.5 `center()` computes `(work area - window size) / 2` on the primary monitor; only `prevent_overflow()` shrinks the
  size to the work area, and the builder did not call it. The fixed 780x560 minimum could also exceed a 200 % work area (960x492).
- Fix: `main.rs` calls `.prevent_overflow()` and passes `min_window_size(work area, scale)` as the minimum, re-applied on `ScaleFactorChanged`.
- Verified: unit test `min_window_size_fits_the_work_area` and the Tauri source above. Not reproduced: changing this PC's display scale is off limits,
  so no window was opened on a small work area.

## Focus after hiding an update went nowhere (2026-12-12, fixed in the 1.5.0 redesign slice 5)
- Symptom: after «Скрыть» or «Отложить» in the update details the focus was lost (the page body).
- Cause: the handler called `show-hidden-updates.focus()` inside `operation()`, which disables that button (with the rest) while `busy`; a disabled
  button takes no focus.
- Fix: the focus call runs after `await operation(...)`, only when the action succeeded.
- Verified: `testCompactDetails` step 7 (hide rule from the details view) expects the focus on `#show-hidden-updates`.
