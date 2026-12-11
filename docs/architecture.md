# Architecture

## Code map (`src-tauri/src`)
- `main.rs`: Tauri commands, `AppState`, `CheckedView` (current snapshot, inspected package, Windows Update result, queue plan), offline sets.
- `inventory.rs`: device scan through SetupAPI and device properties (`InventorySnapshot`, `Device`, problem codes).
- `updates.rs`: Windows Update Agent COM search for driver updates, cancellable; `UpdateWarning`, partial results.
- `update_rules.rs`: hidden updates (`.data/update-rules`).
- `update_cache.rs`: last complete Windows Update result, shown at start (`.data/updates-cache.json`); display only, never used for downloads.
- `device_profile.rs`: device profile export and reading the catalog id from a profile (opens the catalog in the browser).
- `catalog.rs`: Microsoft Update Catalog search inside the app. `search_catalog(instance_id)` queries `Search.aspx` by the device's ids (up to 4,
  most specific first, stops at the first with rows), parses the first page (25 rows, one linear pass, `MAX_ROWS` 100), merges the per-Windows-release
  duplicates and adds a display-only version comparison (OEM drivers only). `catalog_download_url(update_id)` POSTs `DownloadDialog.aspx` and returns
  one URL that passes `packages::windows_update_package`. The UI puts that URL into the pasted-link path (`inspect_package`), so download, signature
  checks and binding are unchanged. HTML is untrusted text; fixtures of real pages are in `src-tauri/fixtures/catalog/`.
- `packages.rs` + `packages/`: `inf.rs` (INF parse, catalog check with `WinVerifyTrust`/`CryptCATAdmin`), `archive.rs` (CAB/ZIP extraction, path safety),
  `download.rs` (resumable downloads with limits and cancel), `bundle.rs` (portable single-driver ZIP), `offline.rs` (offline sets: 2+ drivers, size limits).
- `installation.rs`: plan (`InstallationPreview`, `allows_update`), current binding check, package fingerprint, backup of the current driver.
- `installation/backup_all.rs`: "Save all drivers" (`backup_all_drivers` / `cancel_backup_all`, progress over a `Channel`, `ChangeGuard` for the whole
  batch). One ordinary backup per present device on an `oemN.inf` driver, made by the unchanged `backup_current` path (`backup_current_cancellable`
  adds a cancel token); a device that already has a copy of the same package, confirmed by the manifest hash plus the INF and CAT hashes against the
  driver store, is reported "already saved" and not copied again. `backup_preflight` (also run by the single-device path) refuses a package folder
  over 1 GiB (`too_large`) or too little free disk space (`no_space`) before anything is copied. The report is not stored.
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
