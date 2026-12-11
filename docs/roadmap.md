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

4. **Background refresh with a non-blocking search** (dev; concurrency). Run the WUA search without `operation()` busy and without the rescan that
   resets the checked package and queue plan. Define what may run beside it (scan, inspection, queue). Then start it on its own when a cached list is
   shown: only on a click or Enter on the tab, not on arrow keys, and not for a cache younger than about an hour.

## 1.4.0 — backups
1. **Back up all third-party drivers** (dev). One action: for each present device on an OEM driver (`oem*.inf`), call the existing unelevated
   `backup_current` once per driver package (dedupe by package fingerprint), with progress and cancel; skip in-box drivers; report what was
   saved and what failed. Optionally save the result as an offline set (existing format) for reinstalling Windows.
2. **Backup library: sizes and deletion** (dev; dataLoss). Show each backup's size and total; delete a chosen backup after a check that no
   journal record still needs it (pending update or restart confirmation); never delete the newest backup of a device without a confirmation.
   Uniinstaller's `docs/backups.md` has the order and checks to reuse.
3. **Devices without a driver first** (small, UI). Problem code 28 devices sorted to the top of the device list with "Найти драйвер" that
   starts the catalog search from 1.3.0.

## Later, only with sandbox proof
- **DriverStore cleanup**: list old versions of OEM packages not bound to any device and remove them (`pnputil /delete-driver` or
  `DiUninstallDriver`) in the elevated child with the same confirmation and journal; backup first. Destructive: critic on Fable, sandbox only.
- Split `ui/app.js` (3100 lines) and `main.rs` (1700 lines) only along the lines touched by the items above.

## Rejected
- Third-party driver databases (DriverPack-style): unsigned sources and licensing; the app only installs packages whose signed catalogs verify.
- `panic = "abort"` for size: breaks the restore point's panic handling.
