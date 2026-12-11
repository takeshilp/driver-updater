# Architecture

## Code map (`src-tauri/src`)
- `main.rs`: Tauri commands, `AppState`, `CheckedView` (current snapshot, inspected package, Windows Update result, queue plan), offline sets.
- `inventory.rs`: device scan through SetupAPI and device properties (`InventorySnapshot`, `Device`, problem codes).
- `updates.rs`: Windows Update Agent COM search for driver updates, cancellable; `UpdateWarning`, partial results.
- `update_rules.rs`: hidden updates (`.data/update-rules`).
- `update_cache.rs`: last complete Windows Update result, shown at start (`.data/updates-cache.json`); display only, never used for downloads.
- `device_profile.rs`: device profile export and Microsoft Update Catalog search by hardware id.
- `packages.rs` + `packages/`: `inf.rs` (INF parse, catalog check with `WinVerifyTrust`/`CryptCATAdmin`), `archive.rs` (CAB/ZIP extraction, path safety),
  `download.rs` (resumable downloads with limits and cancel), `bundle.rs` (portable single-driver ZIP), `offline.rs` (offline sets: 2+ drivers, size limits).
- `installation.rs`: plan (`InstallationPreview`, `allows_update`), current binding check, package fingerprint, backup of the current driver.
- `installation/history.rs`: operation journal under `.data/history`, `launch` of the elevated child, reconciliation after a crash or restart.
- `installation/restore_process.rs`: the elevated child (`--restore-driver <request>`, `ShellExecuteEx` runas), request validation, exit codes.
- `installation/recovery.rs`: the change itself in the child: `SetupCopyOEMInfW`, `DiInstallDevice`, `DiRollbackDriver`, backup restore.
- `installation/restore_point.rs`: the optional Windows restore point (`SRSetRestorePointW`, late-bound WMI check, COM security), made by the child.
- `installation/binding_sandbox.rs`: ignored test that installs and rolls back on a synthetic device inside Windows Sandbox.
- `self_update.rs`: portable layout (`portable-release.flag`, `versions/<v>/`, `rust-active-version.txt`), launcher forwarding, GitHub latest release,
  signed manifest check, payload digest, activation only after the new version signals ready.
  Release payload: `driver-updater.exe` + `portable-release.flag` (since 1.2.5). Every Rust updater since 0.2.0 needs only these two
  (0.8.1+ also check the signed manifest the installer writes). 0.1.0 (.NET) needs `DriverUpdater.App.*` and rejects such a release before
  activation (before `versions/<v>` and `active-version.txt`) with an update error. `root()` still accepts a 0.1.0 root.

UI: `ui/index.html`, `ui/styles.css`, `ui/app.js` (one file, ~3100 lines; Russian strings inline). Tests: `tests/queue-webview.mjs`, sandbox scripts.

## Binding chain
Every destructive call is bound to what the user saw: an inspection id (random, per inspection) and `Arc` identity of the package report, the
inventory snapshot it was checked against, and the queue plan id. A stale id returns `STALE_INSPECTION` / `STALE_QUEUE_PLAN`. Before a change the
current driver (INF and version) is checked again against a fresh scan. One change at a time (`ChangeGuard`); the window refuses to close during one.

## Data (`<portable root>/.data` or `DRIVERUPDATER_RUST_WORKDIR`)
`packages/` (downloads and extractions), `backups/` (current driver copies with `manifest.json` and `manifest.sha256`), `history/` (journal),
`update-rules`, `updates-cache.json` (display only), `webview/` (WebView2 profile). History events may carry `restorePoint` (display only).
