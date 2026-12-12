# Roadmap after 1.2.4 (written 2026-12-11)

Each item: why, how, files, tests, dev-cycle tier. "dev" = planner -> critic (by risk) -> coder; "small" = done directly with tests.
Every release: `.\dev.ps1 Test`, `Clippy`, UI test, `Publish`, `TestPortable`, `TestLocalUpgrade -FromVersion <last public>`, then the owner's go.

## Measurements behind the plan (2026-12-11, owner's PC, 352 devices)
| What | Value | Note |
|---|---|---|
| Cold start to UI ready | 0.8 s | fresh WebView2 profile |
| Device scan | 161 ms median, 178 ms p95 | fine, no work planned |
| Windows Update driver search | 40.6 s | the slowest step the user waits for |
| Release zip / unpacked | 15.0 MB / 37.4 MB | `driver-updater.exe` 17.0 MB; .NET bridge ~20 MB unpacked |
| CI | unit + clippy pass; UI test fails `No application WebView` | output of the app is discarded, cause unknown |
| Backups | no size display, no deletion, no retention | a GPU driver backup is ~1 GB |

## 1.2.5 — maintenance: green CI, smaller download
Released 2026-12-11 with all five items. After publication `TestUpgrade` passed from the public 0.2.0, 0.7.0, 0.8.1 and 1.2.4; an
un-migrated 0.1.0 answered "Да" showed its update error and stayed intact (`versions/` held only `.update.lock`).

1. **CI UI test** (small). Make `tests/queue-webview.mjs` keep the app's stderr in the work folder and, on `No application WebView`, print the
   child's exit code, the last stderr lines and `/json/list`; raise the attach timeout on CI (`process.env.CI`) to 90 s. Push to a `claude/*`
   branch, read the log, fix the cause (expected: WebView2 cold start on the runner, or the debug exe failing early). Also make the
   benchmark modes kill their child before exit so `.local/queue-webview-*` is removable.
2. **Release profile** (small). `[profile.release]` `lto = "fat"`, `codegen-units = 1`, `strip = "symbols"`; keep `panic = "unwind"`
   (the restore point thread relies on catching a panic). Measure exe size and start time before/after; run `TestPortable`.
3. **Drop the .NET bridge from the payload** (owner decision 2026-12-11: no more 0.1.0 support). Done 2026-12-11: the bridge and the `migration/`
   folder are gone, the build needs no .NET; zip 3.9 MB / unpacked 11.3 MB (was 15.0 / 37.4 MB, 2 files instead of 36). 0.1.0 offers the update,
   then shows an update error and stays intact. Old Rust launchers 0.2.0 .. 1.2.4 forward to the new payload (checked locally); the real old
   installers are checked after publication with `TestUpgrade`.
4. **Lock helper** (small). 55 copies of `.lock().map_err(|error| error.to_string())?` -> one `fn locked<T>(&Mutex<T>) -> AppResult<MutexGuard<T>>`.
   Pure refactor, no behavior change; tests must stay identical.
5. **Done 2026-12-11.** **Restore point "off" in the sandbox** (small, sandbox). `Disable-ComputerRestore C:` in the guest, expect `off` and the Yes/No dialog
   answered "Нет" -> `cancelled`, driver unchanged. Closes the main unverified branch of 1.2.4.

## 1.3.0 — finding drivers
Released 2026-12-12 with items 1 (without the background refresh), 2, 3 and 1.4.0 item 1 (save all drivers); item 4 is deferred.

1. **Instant results with a background refresh** (dev; storedFormat). Save the last Windows Update result (`.data/updates-cache.json`:
   time, Windows build, device fingerprint, candidates without download URLs or with them re-validated on use). On start show it with
   "Проверено N мин назад" and run the search in the background; the user waits 0 s instead of ~40 s. The cache is display only: installing
   still goes through a fresh search key and the existing download + inspection + binding checks, so a stale cache cannot install anything.
   **Done 2026-12-11 without the background refresh** (`update_cache.rs`): the cache is shown at start with "Из прошлой проверки" badges and no
   actions, and «Проверить обновления» replaces it. It stores no packages or URLs, only complete results, and is dropped on another app or Windows
   version, a changed driver on a matched device, or an age over 30 days. The background search is item 4.
2. **Why Windows Update finds nothing** (dev; small UI). Read (read-only) the policies that hide drivers: `ExcludeWUDriversInQualityUpdate`,
   WSUS (`WUServer`, `UseWUServer`), `DoNotConnectToWindowsUpdateInternetLocations`, `SearchOrderConfig`, and show one warning line with the
   reason and the catalog search as the way out. Today the search silently returns 0 on such PCs.
   **Done 2026-12-11** (`updates::policy_note`, shown in the search status and saved in the report as `policyNote`). `SearchOrderConfig`
   and the `DriverSearching` policies were left out: they steer Plug and Play's automatic driver search, not the WUA search the app runs.
3. **Microsoft Update Catalog search inside the app** (dev; security: untrusted HTML, network). Today the app opens the catalog in a browser
   and the user copies a link back. New: search the catalog by the device's hardware ids (most specific first), parse the result table
   (title, version, date, size, classification, update id), get the download URLs from `DownloadDialog.aspx`, and hand the chosen CAB to the
   existing `download_and_inspect` path, which already verifies catalogs and signatures and binds the result to the device. Only
   `catalog.update.microsoft.com` and its download hosts; size limits as today; HTML parsing without a new dependency if possible
   (regex over the stable table ids), with fixtures from real pages (`.local/update-oem-fixture/search-*.html` exists).
   Risk: the site is not an API and may change; failure must fall back to "Открыть каталог в браузере". Owner approved (2026-12-11).
   This is the feature that finds newer drivers than Windows Update offers.
   **Done 2026-12-12** (`catalog.rs`, device details "Каталог Microsoft"; the fallback button opens the catalog in the browser with the id that
   found rows). Left out (each a `// shortcut:`): only the first results page (25 newest rows, 3 distinct packages for a typical NIC); rows for
   other Windows releases collapse to the first update id; an update with several files is refused; no cancel (20 s budget); version badges only
   against `oem<N>.inf` drivers; ids without a vendor and device token are not searched in-app; "n/a" versions are not read from the title. Packages
   over 512 MiB get a disabled button and a hint. The dialog's SHA-256 is not compared (TLS plus the catalog signature checks gate the package).

4. **Background refresh with a non-blocking search** (dev; concurrency). Run the WUA search without `operation()` busy and without the rescan that
   resets the checked package and queue plan. Define what may run beside it (scan, inspection, queue). Then start it on its own when a cached list is
   shown: only on a click or Enter on the tab, not on arrow keys, and not for a cache younger than about an hour.

## 1.4.0 — backups
Released 2026-12-12 with items 1 to 4 (item 1 shipped earlier in 1.3.0).

1. **Back up all third-party drivers** (dev). One action: for each present device on an OEM driver (`oem*.inf`), call the existing unelevated
   `backup_current` once per device (a copy is bound to one instance id, so a shared package is copied once per device it serves; here 5 packages,
   ~3 MB), skipping devices that already have a confirmed copy of the same package, with progress and cancel; skip in-box drivers; report what was
   saved and what failed. Optionally save the result as an offline set (existing format) for reinstalling Windows.
   **Done 2026-12-12** (`installation/backup_all.rs`, button "Сохранить все драйверы" on "Восстановление"). Measured on this PC: 50 present devices on
   `oemN.inf` in 45 packages, 3.06 GB in the driver store, of which `nv_dispi.inf` (NVIDIA display, 218 files) is 2.94 GB. `MAX_DIRECT_PAYLOAD` is
   1 GiB, so that package cannot be backed up and **NVIDIA cannot be updated through the app** (an update needs a backup first); the batch lists it as
   "Слишком большой пакет" and the single-device path now says so up front instead of copying 1 GB and failing with a misleading message. Raising the
   limit is a separate item: it must also raise the inspection of copies, `verify_backup` and the elevated restore, and the disk budget (inspection
   stages one copy, the backup is the second). Not done: saving the result as an offline set (sets hold 2..16 bundles up to 2 GiB); a shared scan
   snapshot (each device scans twice, ~0.17 s each).
2. **Backup library: sizes and deletion** (dev; dataLoss). Also sweep the leftovers of a killed backup: `backups/.pending-*` and
   `packages/inspect-*` (ignored by `list_backups`, never removed today); the sweep must not touch any `backup-*` folder. Show each backup's size and total; delete a chosen backup after a check that no
   journal record still needs it (pending update or restart confirmation); never delete the newest backup of a device without a confirmation.
   Uniinstaller's `docs/backups.md` has the order and checks to reuse.
   **Done 2026-12-12** (`installation/library.rs`, the library card on "Восстановление"). Sizes come from `list_driver_backups` only (a per-file walk,
   4 ms for a 3-file fixture; not measured on the owner's ~1500 files). Delete: dialog with the size and "нельзя вернуть", an extra warning for the newest
   or the only copy of a device (allowed after it), hard refusal while the journal may still need the copy (restore targets and every unconfirmed record
   count; the refusal text says how to unblock), rename-then-delete. Sweep: `.pending-*`, `.deleting-*`, `packages/inspect-*` at the first window's start
   (see `architecture.md`). Left out (each a `// shortcut:`): unreadable copies are not listed and cannot be deleted from the app; records the reconcile
   never confirms keep blocking their copies; no bulk delete or retention policy.
3. **Devices without a driver first** (small, UI). Problem code 28 devices sorted to the top of the device list with "Найти драйвер" that
   starts the catalog search from 1.3.0.
   **Done 2026-12-12** (`deviceOrder` in `ui/app.js`): connected code-28 devices sort first and their catalog button reads "Найти драйвер";
   it runs the same read-only catalog search. Checked by the device-filter fixture in the UI test.

4. **Back up and update drivers whose INF includes system INFs** (dev; security; first in line after item 2). On the owner's PC 26 of 50
   third-party drivers fail inspection with `unsupported_layout` (`Include`/`Needs` of in-box INFs such as `input.inf` or `ks.inf`,
   `CopyINF`, empty copy sections, files supplied by an included INF) and 4 AMD devices are bound through a compatible id, which the backup
   check refuses. Both block backups and therefore updates (see `bugs.md`, 2026-12-12). Plan which layouts can be verified safely (included
   INFs only from `%windir%\INF`, signed by Windows) and whether a compatible-id binding may be backed up when Windows itself chose it, without
   weakening the binding chain; Fable critic.
   **Done 2026-12-12 (not released; host run: 48 of 50 saved, was 19; sandbox run passed)** (`packages/inf.rs`, `installation::binds`, see `bugs.md` and
   `architecture.md`): only the sections Windows runs here are checked, in-box `Include`/`Needs` are accepted, unused `SourceDisksFiles` entries are
   optional, a backup refuses a store folder with a signed file the evidence lacks, and a compatible-id binding is saved (manifest
   `matchingDeviceId`) and restored when the package is still in the driver store. Left out (each a `// shortcut:`): `CopyINF`/`CopyFilesOnly`
   stay refused (only the NVIDIA display driver here); an update package that lists other-architecture files is refused late in `apply()`; an
   update matched only by a compatible id is still blocked by `preview`; a compatible-id restore after the package was deleted is refused.

## 1.5.0 — redesign (owner's spec, 2026-12-12)
Spec: `docs/design/redesign.md`; mockups `docs/design/light.png`, `dark.png`, `transparent.png`, `appearance.png` (the Driver Updater part of
a joint Uniinstaller/Updater design). UI only: package verification, device matching, the binding chain, installation and recovery rules and
the Russian wording of existing states stay as they are. Placed after 1.4.0 so the catalog search and the backup screens from 1.3.0/1.4.0 are
moved into the new shell once, with the rest. `ui/app.js` and `ui/index.html` change throughout, so the planner splits the work into slices
that each keep `tests/queue-webview.mjs` green (update its selectors with the layout, never drop a check).
1. **Shell** (dev; largeChange). 240 px sidebar with the five sections (Устройства, Обновления, Пакеты, Очередь, Восстановление), the
   **Управление** group (Обновить устройства, Сохранить отчёт, Каталог Microsoft), the computer model, Windows edition and **Версия
   приложения** at the bottom; page heading with a result count and the source/last-check line (the cache from 1.3.0 feeds it); one toolbar
   row (search, provider filter, show hidden, sort). Replaces today's tabs; keyboard: Ctrl+F, F5, Ctrl+Shift+S, arrows, Enter, Escape.
2. **Updates workspace** (dev). 72 px rows (device icon by class, name, class, proposed version), a 414 px detail panel in the spec's order:
   installed → available comparison, provider/size/date rows, the match statement (exact hardware id only when verified), «Скрыть или
   отложить», «Сведения», the consequence line, «Проверить пакет» and «В очередь». «Выбрать несколько» switches rows to checkboxes and
   reuses the existing batch intake. Sort by name, package size, driver date; selection and scroll survive changes.
   **Done 2026-12-12 (slice 3, not released).** Windows Update gives no version, so the cached `version` field planned in the critique was not
   added; the version in the panel is parsed from the title and says so. `size` (WUA `MaxDownloadSize`) is the only new stored field.
3. **The other sections in the new shell** (dev). Устройства, Пакеты, Очередь, Восстановление (Резервные копии, Журнал операций) and the
   verification → plan → confirmation → execution → result steps as the spec's table describes; the empty, filtered-empty and failure
   states with their own wording and «Сбросить фильтры» / «Повторить поиск».
   **Done 2026-12-12 (slice 4, not released).** UI only: no command, argument, confirmation or stored format changed. Device, package and backup
   rows share the update rows' look at 56 px; the device actions moved to the bottom of the card; the package report is numbered steps (CSS
   counters) with explanatory lines around «Установить обновление»; the queue badge counts only drivers still to install; the recovery switch is a
   segmented control; «Сбросить фильтры» in both backup lists, «Повторить сканирование» and «Перейти к обновлениям» in the empty states. Not
   done: a live stepper, Windows' localized class names in device rows, a marked failed step of a package check (each has a `// shortcut:`).
4. **Appearance** (dev; storedFormat: a new preference). The palette button in the title bar and the «Оформление» popover; themes
   Светлая (default), Тёмная, Прозрачная as CSS variables from the spec's colour table; «Прозрачность фона» 10–65 % in steps of 5, default
   45 %, kept when leaving the theme; saved in the app's own preferences (`localStorage`, as the queue and the restore point choice are).
   Decided: the spec's gradient imitation (a `// shortcut:` names real Mica/Acrylic as the upgrade); stored as `driver-appearance-v1` in `localStorage`.
5. **Sizes, contrast, accessibility** (dev). 1180 × 800 default and 780 × 560 minimum (compact navigation, details as a focused view with
   «Назад»), 100–200 % scaling, 4.5:1 text and 3:1 control contrast in all three themes (both transparency limits), 2 px focus outline,
   Windows contrast themes, reduced motion. Verify with screenshots from the WebView test harness on fixtures (stale results, ambiguous
   matches, verification failure, no backup, restart prompt, interrupted queue); never with a real driver change.
   **Done 2026-12-12 (slice 5, not released).** Below 900 px all four list/detail pairs show the list or the details (`«Назад»`, Enter, Escape);
   the window clamps to the work area (`prevent_overflow`, minimum shrinks, re-clamped on a scale change); the two versions stack in a narrow
   panel; disabled buttons keep full opacity in forced colours; the UI test gained the harness viewport, `visibleInside`, the accessibility-tree
   audit, Tab-ring and motion guards, forced colours in both palettes and the state pictures. Contrast themes are emulated, not a real Windows
   theme, and 150 % scaling is checked by viewport, not by Windows (each has a `// shortcut:`).

## Later, only with sandbox proof
- **DriverStore cleanup**: list old versions of OEM packages not bound to any device and remove them (`pnputil /delete-driver` or
  `DiUninstallDriver`) in the elevated child with the same confirmation and journal; backup first. Destructive: critic on Fable, sandbox only.
- Split `ui/app.js` (3100 lines) and `main.rs` (1700 lines) only along the lines touched by the items above.

## Rejected
- Third-party driver databases (DriverPack-style): unsigned sources and licensing; the app only installs packages whose signed catalogs verify.
- `panic = "abort"` for size: breaks the restore point's panic handling.
