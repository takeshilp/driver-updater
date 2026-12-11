# Windows restore point before a driver change

Optional and opt-in. A checkbox "Создать точку восстановления Windows" sits next to every change button (update, backup restore, Windows rollback).
Default off; the last choice is kept in `localStorage` key `driver-restore-point` (`"1"` / `"0"`). It has no safety meaning, so nothing is stored on
the Rust side. Code: `src-tauri/src/installation/restore_point.rs`, used by `restore_process.rs` (the elevated child) and `history.rs` (the journal).

## Where and when
The point is made by the elevated `--restore-driver` child, never by the Tauri process. Order in the child:
`require_elevated` -> `decode` -> COM security (only when asked) -> lock -> prepare / current-binding check -> `confirm` (the text names the point)
-> **point** -> on `off` / `failed`, a prompt -> apply / `system_rollback`. A declined change makes no point.
Per change, not per queue: queue items are installed one click at a time, each by its own child. Windows' frequency rule (24 h by default) skips
the repeats and the UI shows that as `skipped`. There is no rate limit of our own.

## API
`SRSetRestorePointW` from System32's `srclient.dll`, loaded by hand (`LoadLibraryExW` with `LOAD_LIBRARY_SEARCH_SYSTEM32` + `GetProcAddress`),
because the `windows` crate's own call links sfc.dll. `BEGIN_SYSTEM_CHANGE`, then `END_SYSTEM_CHANGE` at once with the returned sequence number
(so no point stays open after a crash). Type `DEVICE_DRIVER_INSTALL`. `RESTOREPOINTINFOW` (528 bytes) and `STATEMGRSTATUS` (12 bytes) are packed
in the SDK and declared by hand (a unit test checks the sizes). The description is `Driver Updater: <device name>` (control and bidi characters
removed, at most 255 UTF-16 units, never cut inside a surrogate pair). Never `CANCELLED_OPERATION`; the child never reads or writes
`SystemRestorePointCreationFrequency`. A debug build never reaches the API: `create` and `real` return `failed` before they load anything, and
`keep_com_security` does nothing. Tests that really change anything run only in Windows Sandbox with the release child.

## Outcomes (`PointOutcome`, snake_case in JSON)
- `created`, `skipped`, `unconfirmed`: the change goes on.
- `off`: BEGIN status 1058 (the System Restore service is disabled).
- `failed`: optional `code` (the BEGIN status); a missing DLL or symbol, a debug build or a panicked thread have no code.
- `timed_out`: the wait (10 min) ran out.
- `unknown`: only for records written by a later build; this build never produces it.

Created or skipped is told by sequence numbers: before BEGIN the child reads the highest `SequenceNumber` of `root\default:SystemRestore`; a
returned number above it is `created`, equal or older is `skipped`. The WMI read is late-bound (`CoGetObject("winmgmts:...")`, `ExecQuery`,
`_NewEnum`, `SequenceNumber` through `IDispatch`) so that `Cargo.toml` needs no new feature; it is capped at 5000 items. A failed read gives
`unconfirmed`: the number is shown and "new" is not claimed. Not ported from uniinstaller: the description/time fallback and the CIM date parser.

## COM security
Asking System Restore for a point needs the caller to allow call-backs from the service. When the request asks for a point (release build only),
`run` starts the thread `com-keeper` right after `decode`, before the lock and the first MessageBox: it joins the MTA, calls `CoInitializeSecurity`
with the absolute descriptor `O:BAG:BAD:(A;;0x1;;;LS)(A;;0x1;;;NS)(A;;0x1;;;PS)(A;;0x1;;;SY)(A;;0x1;;;BA)` (`PKT_PRIVACY`, `IDENTIFY`,
`EOAC_DISABLE_AAA | EOAC_NO_CUSTOM_MARSHAL`) and parks for ever. Its HRESULT is kept; a failure becomes `comCode` on the point. Without the flag
the child is exactly as before. This is process-wide, so it also reaches class and co-installers Windows runs inside the child during
`DiInstallDevice` / `DiRollbackDriver`. It is verified only on the synthetic sandbox device. Upgrade: make the point in a separate elevated child
if a real installer misbehaves with the box checked.

## Bounded wait
`create_with(wait, f)` runs `f` on its own thread and waits with `recv_timeout`: `Timeout` -> `timed_out`, `Disconnected` (the closure panicked)
-> `failed`. `timed_out` never offers to go on: the change is cancelled, because the point may still be in the making. After it the child
exits while the thread may still be inside the API; the service may still produce the snapshot; nothing is killed on purpose.

## Elevated texts
- `confirm_text` adds `Перед изменением будет создана точка восстановления Windows (старые точки могут быть удалены).` when a point was asked for
  (Windows may delete the oldest points and previous versions of files to stay inside its quota; the app cannot undo that). The title stays
  "Изменение драйвера", which the sandbox watcher looks for.
- `off` / `failed`: Yes/No (default No) "Не удалось создать точку восстановления Windows: <reason>. Продолжить без точки восстановления?"
  Yes goes on, No exits `DECLINED`.
- `timed_out`: OK only, then `DECLINED`.

## Journal and UI
`DriverChange.restorePoint` (display only) is written by the child through `record_result(request, outcome, point)` and read by `launch` into
`ChangeResult`. It is read leniently (`restore_point::lenient`): a value that does not parse becomes `None` and never drops the event; an unknown
outcome becomes `unknown`. It is not in the diagnostics export. The UI shows the point in the action status, the result banner and the device
history (`restorePointText` is defensive and uses `textContent` only). When a point was asked for, the result is not `cancelled` and it carries
no record, the UI says "Сведений о точке восстановления нет."

## Not done
A registry pre-check of system protection (`DisableSR`); a rate limit; END after the change; keeping END's failure code; the point in "recent
changes" and the diagnostics export; a point per queue batch. The point is made after `prepare`, so it also holds the staging copy under
`C:\Windows\DriverUpdater-<hex>`; harmless.

## Verification
- Unit tests: struct sizes, the status and classification tables, descriptions, serde (round trip, unknown outcome, bad values), the bounded wait
  (timeout, panic), the COM descriptor (absolute, round-trips to the SDDL), the confirmation text, the request field, journal reading.
- UI test (`tests/queue-webview.mjs`): the checked box sends `restorePoint: true` and the recorded point is shown; a result without a record says
  so; the queue sends `false` with the box unchecked.
- Sandbox (`.\dev.ps1 TestBinding -OemFixture <dir> [-UpdateFixture <cab>]`): the guest runs `Enable-ComputerRestore`; the test makes a real
  history event (`begin_test_event`), runs the release child with a point, reads the event back and prints
  `Restore point before restore: Some(RestorePoint { outcome: Created, ... })`; with `-UpdateFixture` the update also asks for a point and prints
  `Restore point before update: ...` (normally `Skipped` with the first point's number: Windows' once-a-day rule, which proves the classification
  against the real service). `Unconfirmed`, a COM security error or a failed point fail the run. `point.log` (`Get-ComputerRestorePoint`) is kept in
  the session output. A watcher in the test answers a later failure prompt of the child with No. The host timeout is 300 s with `-OemFixture`.

Result of the run on 2026-12-11 (`-OemFixture` and `-UpdateFixture release.cab`, Windows 11 guest, release child):
`Restore point before restore: Some(RestorePoint { outcome: Created, sequence: Some(2), code: None, com_code: None })` and
`Restore point before update: Some(RestorePoint { outcome: Skipped, sequence: Some(2), code: None, com_code: None })`; `point.log` listed one
point, sequence 2, type 10, description `Driver Updater: <device name>`. The point leaves a `STORAGE\VOLUMESNAPSHOT\...` device behind (see `docs/bugs.md`).

Protection off (added 2026-12-11): before that cycle the test runs `Disable-ComputerRestore`, makes a restore with a point and expects
`Restore point when protection is off: Some(RestorePoint { outcome: Off, ... })`, the "go on without a point?" prompt answered No, `Cancelled`
and the driver unchanged; then `Enable-ComputerRestore`. Measured run: `Off` (sequence None), then `Created` (2), then `Skipped` (2), 33 s in the guest.
`Failed` and `TimedOut` remain covered by unit tests only.
