# Architecture

## Code map (`src-tauri/src`)
- `main.rs`: Tauri commands, `AppState`, `CheckedView` (current snapshot, inspected package, Windows Update result, queue plan), offline sets.
- `inventory.rs`: device scan through SetupAPI and device properties (`InventorySnapshot`, `Device`, problem codes).
- `updates.rs`: Windows Update Agent COM search for driver updates, cancellable; `UpdateWarning`, partial results. A candidate carries `size`
  (WUA `MaxDownloadSize` in bytes, display only, `None` unless a whole number in 1..=`MAX_UPDATE_SIZE` = 4 GiB; it is the whole update's figure, not the one CAB the app fetches).
- `update_rules.rs`: hidden updates (`.data/update-rules`).
- `update_cache.rs`: last complete Windows Update result, shown at start (`.data/updates-cache.json`); display only, never used for downloads.
  Candidates may carry `size` (optional, `#[serde(default)]`, bounded in `valid()`; `VERSION` stays 1: a 1.4.x file loads with no size, 1.4.x drops the field).
- `device_profile.rs`: device profile export and reading the catalog id from a profile (opens the catalog in the browser).
- `catalog.rs`: Microsoft Update Catalog search inside the app. `search_catalog(instance_id)` queries `Search.aspx` by the device's ids (up to 4,
  most specific first, stops at the first with rows), parses the first page (25 rows, one linear pass, `MAX_ROWS` 100), merges the per-Windows-release
  duplicates and adds a display-only version comparison (OEM drivers only). `catalog_download_url(update_id)` POSTs `DownloadDialog.aspx` and returns
  one URL that passes `packages::windows_update_package`. The UI puts that URL into the pasted-link path (`inspect_package`), so download, signature
  checks and binding are unchanged. HTML is untrusted text; fixtures of real pages are in `src-tauri/fixtures/catalog/`.
- `packages.rs` + `packages/`: `inf.rs` (INF parse, catalog check with `WinVerifyTrust`/`CryptCATAdmin`), `archive.rs` (CAB/ZIP extraction, path safety),
  `download.rs` (resumable downloads with limits and cancel), `bundle.rs` (portable single-driver ZIP), `offline.rs` (offline sets: 2+ drivers, size limits).
  INF layout rules (`Inf::layout`, 1.4.0): only the install sections Windows runs on this machine count (the sections `models()` resolves, the
  resolved `ClassInstall32`, their `.CoInstallers/.HW/.Services/.Interfaces/.Wdf/.Components/.Software/.Filters` and the install-interface sections
  named by `AddInterface` field 3). `Include` may name only a regular `%windir%\INF\*.inf` that `SetupVerifyInfFileW` scores `SIGNERSCORE_INBOX`;
  `Needs` only sections of those included INFs, never one the INF defines itself; an empty copy section is harmless, an undefined one is not;
  `CopyINF`/`CopyFilesOnly` stay refused. `Layout.payload` = `SourceDisksFiles` entries those sections copy (required, catalog-verified);
  `Layout.optional` = the other entries (verified when present, skipped when absent). Files of included INFs are never read from the package.
  `packages::catalog_member` asks the package catalog about a single file (used by the backup completeness guard).
- `installation.rs`: plan (`InstallationPreview`, `allows_update`), current binding check, package fingerprint, backup of the current driver.
- `installation/backup_all.rs`: "Save all drivers" (`backup_all_drivers` / `cancel_backup_all`, progress over a `Channel`, `ChangeGuard` for the whole
  batch). One ordinary backup per present device on an `oemN.inf` driver, made by the unchanged `backup_current` path (`backup_current_cancellable`
  adds a cancel token); a device that already has a copy of the same package, confirmed by the manifest hash plus the INF and CAT hashes against the
  driver store, is reported "already saved" and not copied again. `backup_preflight` (also run by the single-device path) refuses a package folder
  over 1 GiB (`too_large`) or too little free disk space (`no_space`) before anything is copied. The report is not stored.
- `installation/history.rs`: operation journal under `.data/history`, `launch` of the elevated child, reconciliation after a crash or restart.
  `needed_versions` / `rollback_needed` / `needed_versions_now` say which driver versions an unfinished journal record may still need restored.
- `installation/library.rs`: the backup library. `list_with_sizes` (the only caller of `folder_bytes` for the UI list: `list_backups` itself
  stays cheap for the journal and the batch) adds `sizeBytes` (null when a reparse point or an I/O error is inside). `delete_backup` deletes one
  listed copy: the folder must be a direct `backup-<alnum>` child of the canonical `backups/` (a junction named `backup-x` or a junction `backups`
  is refused), its manifest must belong to the instance id and carry the hash the UI listed, the newest copy of a device needs the UI's `newest`
  flag, and a copy whose version the journal may still need is refused (reconciled read first, then a strict re-read of the event files right before
  the rename; an unreadable event file refuses). Commit point: `rename backup-<id> -> .deleting-<id>` (a copy is then unlisted and unusable), then
  `remove_dir_all`, which does not follow junctions. The command holds `ChangeGuard`. `claim_instance` / `leftovers` / `remove_leftovers` are the
  start-up sweep (see Data).
- `installation/restore_process.rs`: the elevated child (`--restore-driver <request>`, `ShellExecuteEx` runas), request validation, exit codes.
- `installation/recovery.rs`: the change itself in the child: `SetupCopyOEMInfW`, `DiInstallDevice`, `DiRollbackDriver`, backup restore.
- `installation/restore_point.rs`: the optional Windows restore point (`SRSetRestorePointW`, late-bound WMI check, COM security), made by the child.
- `installation/binding_sandbox.rs`: ignored test that installs and rolls back on a synthetic device inside Windows Sandbox.
- `self_update.rs`: portable layout (`portable-release.flag`, `versions/<v>/`, `rust-active-version.txt`), launcher forwarding, GitHub latest release,
  signed manifest check, payload digest, activation only after the new version signals ready.
  Release payload: `driver-updater.exe` + `portable-release.flag` (since 1.2.5). Every Rust updater since 0.2.0 needs only these two
  (0.8.1+ also check the signed manifest the installer writes). 0.1.0 (.NET) needs `DriverUpdater.App.*` and rejects such a release before
  activation (before `versions/<v>` and `active-version.txt`) with an update error. `root()` still accepts a 0.1.0 root.

UI: `ui/index.html`, `ui/styles.css`, `ui/theme.js` (appearance, a `<head>` script without `defer` so the saved theme is on `<html>` before the first paint), `ui/app.js` (one file, ~3900 lines; Russian strings inline). Tests: `tests/queue-webview.mjs`, sandbox scripts.

UI shell (redesign slice 1, `docs/design/redesign.md`): a body grid of title bar (workspace column only: window controls) + full-height
`nav.sidebar` + `main.app`. The sidebar holds the brand (a drag region), the five sections as a vertical `role=tablist` of `.nav-item[role=tab]`
(ids `devices-tab` ... `backups-tab`, `.nav-count` badge on the queue tab; `selectTab` and the tab keys, ArrowUp/Down too, are unchanged), the
«Управление» group (`#scan`, `#export-report`, `#manage-catalog`, which only selects the devices tab and clicks `#open-catalog`), the
computer/system profile and `#app-version-button` with a native popover `#app-version-panel` (`#app-version`, `#check-app-update`; the
app-update status stays in the workspace footer). Below 1000 px the sidebar is a 64 px icon rail (labels stay for screen readers). Every
`section.page` starts with a static `header.page-header` (h1 = the tab label, `.count`, `.page-meta` line, `.actions`) followed by a `.toolbar`;
no control moves between panels at run time, so card-local lookups still work. Updates has provider and sort selects (display only, in
`displayUpdateResults`) and `#updates-meta` (source and `lastUpdateCheck` or the cache time; cleared with the results in `resetChecks`).
Escape leaves the compact details view (below) or the recovery history view only when no dialog or popover is open, nothing is `busy` and the
target is not a field; the details view goes first.
Window and compact layout (slice 5): `main.rs` creates the window at 1180 x 800 with `prevent_overflow()` (Tauri clamps the size to the primary
monitor's work area, so the custom title bar, the only drag region, cannot start above the screen) and a minimum of 780 x 560 logical or the work
area when that is smaller (`min_window_size`, unit-tested); `WindowEvent::ScaleFactorChanged` re-clamps the minimum for the monitor the window is
on. Below 900 px (`compactView` in `app.js`, the same query as the CSS block before `forced-colors`) every list/detail `.split` shows one side:
`resultList` (devices, updates, packages, backups) adds a «Назад» button (`#<prefix>-back`, first child of the `.detail-card`) and sets
`split.dataset.view` to `list` or `details`; a click or Enter on a row opens the details and focuses «Назад», «Назад» or Escape (not while `busy`)
returns to the selected row with the list scroll kept (the hidden list keeps `scrollTop`). The search toolbar is hidden in the details view; in
batch mode the list view keeps `#queue-batch-tools` under the list. Opening and closing run no command. A programmatic `.focus()` into a split goes
through `focusAt(target)`, which first shows the side that holds the target. Above 900 px the attribute is ignored. The container query for the
version comparison sits on `#update-details`, never on a `.detail-card` (style containment would restart the step counters of the package report).
Appearance (slice 2): colours are CSS tokens defined in three blocks, `:root, [data-theme="light"]`, `[data-theme="dark"]`, `[data-theme="transparent"]`
(attribute blocks usable on any element, so the popover's thumbnails paint themselves with the real tokens; every token is defined in every block).
`ui/theme.js` sets `html[data-theme]` and `--transparency` (10-65 step 5, default 45) from `localStorage["driver-appearance-v1"]`
(`{"theme","transparency"}`, validated per field, never written on read, a write changes only the touched field); the palette button
`#appearance-button` in the title bar opens the native popover `#appearance` (body level, outside the drag region: Tauri's drag.js would drag the
window from a popover inside `header.window-bar`). «Прозрачная» is a gradient backdrop on `<html>` plus a translucent `--bg` on `body`, not
real window blur. A theme switch touches only `<html>` attributes and the popover, never the app's DOM. Overlays use `--overlay`, cards
`--surface`, fields and non-primary buttons `--raised` with a 3:1 `--control-line` outline, selection `--accent-soft` plus a 1 px `--accent` border.

Updates workspace (slice 3): `resultList`'s `describe` may return `trailing` (right-aligned version), `mark: "chevron"` or `checked: true|false|null`
(checkbox glyph `.row-check` + `aria-checked` on the `role=option` row; `null` draws none); the update list uses all three, other lists none.
Update rows are 72 px (`#update-list .row`, the selected one has a fill and a 3 px stripe, no border). The detail panel (`#update-details`,
built in the show callback of `updateResults` and `appendUpdatePackage`) is, in order: `.detail-hero`, `.version-compare` (installed from
`devicesById`, available = the candidate's version or the one in the Windows Update title, versions wrapped between components with `<wbr>`),
`.update-facts` (provider, size from `size`, date), `.update-package` (target and file selects, `.update-evidence` statement with `data-tone`,
exact only for a `HardwareId` target), `.detail-links` (`#update-rule-toggle` and `#update-technical-toggle` open `#update-rule-actions` and
`#update-technical`, `aria-expanded`/`aria-controls`); the fixed bottom `#update-actions` holds the consequence line and the buttons.
«Открыть в каталоге Microsoft» is created only by `appendUpdatePackage` (never for cached or hidden rows) and sits under «Сведения» when a package
exists. `showEvidence()` keeps «В очередь» disabled (`data-unavailable`, kept by `updateActions()`) while a driver for the device is queued and says
why in the statement note; `renderQueue()` ends with `refreshShownUpdate?.()` so any queue change redraws it. Batch mode: `#queue-batch-tools`
(count, `#queue-batch-pairs` summary, review and cancel) lives in the detail card; a row's checkbox or Space toggles an unambiguous candidate
(`toggleBatchCandidate`, one eligible device and one file), otherwise the choice is made on the panel. The review dialog still confirms the add.
Icons on buttons are CSS (`data-icon` + `::before`).

The other sections (slice 4): device, package and backup rows are `resultList` rows with `trailing` (the version) at 56 px (`.result-list .row`
holds the shared look, `#update-list .row` only the 72 px height); the device row label is the driver-type text. The device, package and backup
panels start with `.detail-hero` and put their field lists in `.facts`; the device actions `#device-tools` sit below `#device-details` in the
card. The package page has a «Источник пакета» card (URL form, offline flow, offline set) and the status row directly under it. The package
report is, in order: hero, «Проверка пакета» (fields, «Замечания», matches, the integrity line), «Перенос пакета» or the unavailable line,
«План установки», «Резервная копия…», «Установка» (only after a verified copy); the `.step` sections are numbered by a CSS counter on
`#package-details`, so the numbers are not in `textContent`. `appendDriverChangeAction` adds display nodes only: `ul.consequences` before the
restore-point label, `p.point-hint` between the label and the button. The queue rows are cards numbered by a CSS counter; the nav badge counts
items not yet installed. Recovery: `.segmented` holds the two `aria-pressed` view buttons (not a tablist, so `const tabs` stays the sidebar);
`#reset-backup-filters` and `#reset-journal-filters` follow the devices' reset pattern. `.button.danger` is the destructive text colour (`--error`).

## Binding chain
Every destructive call is bound to what the user saw: an inspection id (random, per inspection) and `Arc` identity of the package report, the
inventory snapshot it was checked against, and the queue plan id. A stale id returns `STALE_INSPECTION` / `STALE_QUEUE_PLAN`. Before a change the
current driver (INF and version) is checked again against a fresh scan. One change at a time (`ChangeGuard`); the window refuses to close during one.

## Data (`<portable root>/.data` or `DRIVERUPDATER_RUST_WORKDIR`)
`packages/` (downloads and extractions), `backups/` (current driver copies with `manifest.json` and `manifest.sha256`), `history/` (journal),
`update-rules`, `updates-cache.json` (display only), `webview/` (WebView2 profile; its local storage holds the queue, the restore-point box and `driver-appearance-v1` = `{"theme":"light"|"dark"|"transparent","transparency":10..65}`; an unknown value reads as Светлая / 45 and is never rewritten on read). History events may carry `restorePoint` (display only).
Backup folders: `backups/backup-<alnum>/` (listed), `backups/.pending-<rand>` (a copy being written; renamed to `backup-<rand>` as the last step),
`backups/.deleting-<id>` (a copy being deleted).
Backup `manifest.json` (schema 2, hash in `manifest.sha256`) carries `matchingDeviceId` since 1.4.0: the ID Windows matched for the driver
(`DEVPKEY_Device_MatchingDeviceId`, a hardware or a compatible ID; `null` when unknown). A copy without the key reads as `None` and binds by a
hardware ID only; an older app version ignores the key and refuses a compatible-ID copy. `installation::binds` is the one rule used by backup,
restore verification, the elevated child (`recovery.rs` `apply`) and reconcile (`history::matches_driver`): a candidate binds when its INF lists a
hardware ID of the device or exactly the recorded matching ID. In the elevated child a compatible-ID candidate is accepted only when
`SetupCopyOEMInfW` found the package already in the driver store (`StagedOem::existing`), so a manifest cannot bring a new package in through a
generic compatible ID. Updates still need a hardware match (`preview` blocks `compatible_id_only`). Pre-1.4.0 mutex note: windows of versions before 1.4.0 hold no instance mutex.

Start-up sweep (1.4.0): `main()` claims the global mutex `Global\DriverUpdater.Instance` and keeps it until the process ends; only the first window
(`sole`) sweeps. Before the window exists (so this process has no scratch of its own) `setup` lists the direct children `backups/.pending-*`,
`backups/.deleting-*` and `packages/inspect-*` that are plain folders (a reparse point is skipped; a missing, non-folder or junction `backups` or
`packages` gives nothing and is never created) and removes exactly that list in the background. A scratch folder created later, or by another
window, is never in the list. An elevated window owns the mutex under another security descriptor, so an unelevated start counts as not sole. One
global name: a window with another `DRIVERUPDATER_RUST_WORKDIR` also counts. A first 1.4.0 start next to an open older window can remove that
window's live `inspect-*` (it then fails closed: the inspected package is refused, no driver is touched).

Deleting a copy with a file held open by another program: Windows refuses to rename the folder (os error 5, "Отказано в доступе") while a file
inside is open without delete sharing, so the copy stays whole and listed and the app says so; verified by `delete_never_leaves_a_listed_half_copy`.

