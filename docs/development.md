# Development

## Setup
- Rust stable (edition 2024, let-chains, `as_chunks`), Node 24 (UI test only), Windows 11 with WebView2.
- `dev.ps1` sets `CARGO_HOME=.local/cargo`, `CARGO_TARGET_DIR=.local/rust-target`, `DRIVERUPDATER_RUST_WORKDIR=.local/rust-data`, `TEMP/TMP=.local/tmp`.
  Nothing is shared with other projects' cargo caches.
- Windows PowerShell 5.1 works (there is no `pwsh` on the owner's machine); `dev.ps1` checks cargo exit codes itself.
- Git Bash equivalent of the `dev.ps1` env:
  ```
  L=$PWD/.local; export CARGO_HOME=$L/cargo CARGO_TARGET_DIR=$L/rust-target DRIVERUPDATER_RUST_WORKDIR=$L/rust-data TEMP=$L/tmp TMP=$L/tmp PATH="$HOME/.cargo/bin:$PATH"
  ```

## Tests
| What | Command | Notes |
|---|---|---|
| Unit | `.\dev.ps1 Test` | ~1 min cold; 108 pass, 9 ignored (2026-12-12) |
| Lint | `.\dev.ps1 Clippy` | `-D warnings`, also in CI |
| UI | build with `--features tauri/custom-protocol`, then `node tests/queue-webview.mjs` | Launches the debug exe hidden with a CDP port, fakes Tauri calls for destructive paths, ~5 s. Leaves `.local/queue-webview-*`. The harness fixes the viewport at 1180 x 800 (`defaultViewport`, after every `attach`), so the layout does not depend on the screen; sizes tested are 1180x756 and 780x560, the latter in the list and the details view (`-details` pictures), plus a scaled block (1180x756@1.25, 1280x672@1.5, 960x492@2, 780x560@2: `scaled-*.png`), six state pictures (`state-<stale|ambiguous|package-failed|no-backup|restart|interrupted>-<light|dark>-<width>.png`) and forced colours in both palettes (`forced-<dark|light>-780-<list|details>.png`). New in slice 5: `testCompactDetails` (Enter/Escape/«Назад», scroll and focus, batch mode, focus sites, long values, no command), `testAccessibility` (Tab ring on every stop, rail names, selection without focus, motion guard), `axAudit` (CDP accessibility tree: names, glyph leaks, id references) and `stateShots`. `DRIVERUPDATER_UI_SCREENSHOTS=1` also writes `<updates|devices|packages|queue|backups>-<light|dark|transparent10|transparent65>-<width>.png`, `packages-<plan|install>-<variant>-<width>.png` (the report scrolled to a step), `updates-<batch|filtered>-<variant>-<width>.png` (1180x756, 780x560), `appearance-1180.png` (popover open) and `recovery.png` into that folder; page capture works on the hidden window (measured 2026-12-12) |
| Driver install/rollback | `.\dev.ps1 TestBinding [-OemFixture <dir> -UpdateFixture <cab/zip>] [-IncludeFixture <dir>]` | Windows Sandbox only, synthetic device; leaves `.local/sandbox-binding-*`. With `-OemFixture` it also makes a real restore point (`docs/restore-point.md`); host timeout 300 s. With `-IncludeFixture` it also runs `restores_an_include_package_bound_by_a_compatible_id` (log `include.log`); timeout 480 s |
| Restart recovery | `.\dev.ps1 TestRestart` | Windows Sandbox |
| Portable self-update | `.\dev.ps1 Publish`, then `TestPortable` / `TestLocalUpgrade -FromVersion x.y.z` / `TestUpgrade` | Needs signed release assets in `.local/release/<version>` |
| Performance | `node tests/queue-webview.mjs --inventory-performance`, `--queue-performance`, `--windows-update-performance` | Live, read-only |

`-IncludeFixture` takes a folder with `speakers\SteamStreamingSpeakers.inf` and `microphone\SteamStreamingMicrophone.inf` (two WHQL-signed root-enumerated
audio packages that `Include=ks.inf,wdmaudio.inf`), copied from this PC's driver store into the ignored `.local/include-oem-fixture/` (never committed):
`steamstreamingspeakers.inf_amd64_*` -> `speakers`, `steamstreamingmicrophone.inf_amd64_*` -> `microphone` under `C:\Windows\System32\DriverStore\FileRepository`
(without the PNF). It needs the elevated app binary, so the run builds the release exe like `-OemFixture`. The first run doubles as the feasibility check
(portcls must start the driver on a root device in the guest); if the outcome is `Partial`/`RestartRequired` with a problem code in the log, switch the pair
(Virtual Desktop Audio `vdvad.inf`, Oculus VAD, or a UMDF pair with `wudfrd.inf`), never the `Applied` assertion.
Host measure of the INF layout rules (owner-approved, read-only for drivers, tempdir): `backs_up_every_oem` below; before item 4: 50 devices, 19 saved,
30 failed, 1 too large; expected now 49 saved, 0 failed, 1 too large (NVIDIA display), and 49 `already_saved` on the second run.
The ignored unit tests are the sandbox, portable-upgrade and live GitHub release tests; run them only through `dev.ps1`.
One ignored test, `installation::backup_all::tests::backs_up_every_oem_device_without_touching_existing_copies`, needs the owner's consent: it
copies every installed OEM driver package (about 130 MB here, the 2.9 GB NVIDIA package is refused) into a tempdir under `.local/tmp` through the real
`backup_all::run`, verifies each copy, runs the batch again (nothing is copied twice), cancels one run midway and checks that a `backup-SENTINEL1` and a
`.pending-old` folder planted beforehand stay byte-identical. It changes no driver and writes nothing outside the tempdir. Run it with
`cargo test --manifest-path src-tauri/Cargo.toml backs_up_every_oem -- --ignored --nocapture` and the `dev.ps1` env; it prints the device counts and the time of run 1.
One more ignored test, `catalog::tests::live_catalog_search`, is a read-only live request to catalog.update.microsoft.com (a search and one download
dialog): `cargo test --manifest-path src-tauri/Cargo.toml live_catalog -- --ignored` with the `dev.ps1` env. The other catalog tests use pages saved in
`src-tauri/fixtures/catalog/` (`search-results.html`, `search-empty.html`, `download-dialog.html`, captured 2026-12-11 with
`curl -A DriverUpdater "https://www.catalog.update.microsoft.com/Search.aspx?q=<id>"`; the dialog with
`--data-urlencode 'updateIDs=[{"updateID":"<guid>"}]'` to `DownloadDialog.aspx`). Recapture them when the live test fails with "page changed".

## Release
1. Bump the version in `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`, `src-tauri/tauri.conf.json`.
2. `.\dev.ps1 Publish`: release build, payload `driver-updater.exe` + `portable-release.flag`, ZIP, manifest with archive and payload SHA-256, ECDSA P-256 signature by OpenSSL with `.local/signing/update-key.pem`.
   The public key is `KEY` in `src-tauri/src/self_update.rs`.
3. Before publishing: `.\dev.ps1 TestPortable` and `.\dev.ps1 TestLocalUpgrade -FromVersion <last public>` (uses `.local/release/public-<v>`).
   The `panicked ... os error 183` line in the upgrade log is the test's intended failed-start case.
   Never run `Publish` while the version equals a public release: it overwrites `.local/release/<v>`; public fixtures live in
   `.local/release/public-<v>`.
4. Only on the owner's explicit request: fast-forward `main`, then
   `gh release create v<v> --target main --title "Driver Updater <v>" --notes-file <notes> --latest <zip> <manifest.json> <manifest.sig>`
   (`--target` needs a branch or a full SHA). Notes in Russian, style of the previous release. Check afterwards that the downloaded zip's SHA-256
   equals the manifest's and that `releases/latest` is the new tag: the self-updater reads it.
   After `gh release create`: `TestUpgrade` from 0.2.0, 0.7.0, 0.8.1 and the previous public version (it clicks the real update dialog,
   so run it on an unlocked desktop and leave the mouse alone for a minute); on a failure `gh release edit v<previous> --latest`.
- History: 0.8.1 (2026-12-03) was the last public release until 1.2.4 (2026-12-11); 0.8.2 to 1.2.3 were built locally only. 1.2.5 (2026-12-11)
  is the first release without the .NET bridge. 1.3.0 (2026-12-12): catalog search, cached results, policy notes, save all drivers;
  TestUpgrade from 0.2.0, 0.7.0, 0.8.1 and 1.2.5 passed. 1.4.0 (2026-12-12): backup library, devices without a driver first, backups of
  Include/compatible-id drivers; TestUpgrade from 0.2.0, 0.7.0, 0.8.1 and 1.3.0 passed.

## CI
`.github/workflows/windows.yml`: `node --check ui/app.js`, `node --check ui/theme.js`, `dev.ps1 Test`, `dev.ps1 Clippy`, custom-protocol build, `node tests/queue-webview.mjs`.
Then `cargo fmt --check`. Every step passes since run 48834639423 (the UI test's WebView fix is in `bugs.md`).

## Conventions
- One feature per commit, Codex style: "<What changed> in X.Y.Z" when the version is bumped.
- Colours only through theme tokens (`ui/styles.css`, three blocks: light, dark, transparent). A new colour role is defined in all three blocks and added to
  `contrastReport` in `tests/queue-webview.mjs` (token list and pairs) in the same commit; the check fails on a token missing from a block. Overlays
  (dialogs, popovers) use `--overlay`. A popover or any non-clickable element must stay outside `data-tauri-drag-region="deep"` (Tauri's drag.js
  drags the window from it). New motion only inside `@media (prefers-reduced-motion: no-preference)`.
- Icons on buttons: `data-icon="&#xE72C;"` plus `.button[data-icon]::before` (CSS only, so `textContent` writes keep working and the glyph is not in
  the accessible name; measured on WebView2 158). A control that must stay disabled while `updateActions()` re-enables the rest carries
  `data-unavailable` (as the device loop's `data-too-large`).
- Compact layout (slice 5): before a programmatic `.focus()` into a split use `focusAt(target)` (it shows the list or the details side that holds the
  target); a bounds check in the UI test uses `visibleInside` (a hidden element has no rects and must not pass) and checks the hidden side separately;
  `contrastReport`'s token list must equal the light block (the test fails on a difference). A UI test run that fails with "WebView2 closed its
  debugging socket" is the overlay crash of this machine (`docs/bugs.md`): rerun it.
- Markup the tests rely on (slice 4): exactly one `strong` per `#queue-list` row (the profile migration test reads it); the first `.detail-group` of
  `#device-details` is «Драйвер» with its `h3` first (the catalog results go after it); no `role="tab"` outside the sidebar (`const tabs`, Ctrl+F and
  `selectTab` read them all); every `data-driver-action` control stays inside `#devices`, `#backup-details` or the plan output (`updateActions()`
  and `updatePlanActions()` disable only those while `busy`), `data-bundle-action` inside `#package-details`; in `appendDriverChangeAction` the
  restore-point box is the first checkbox, the action the first button and the status its `nextElementSibling`. New buttons in the sections call
  only `scan()`, `selectTab()` or reset a filter; a handler that invokes a driver or backup command is never touched for a display change.
  `testSections` records every command and fails on any of the six that change drivers or backups.
- `.local/` (ignored) holds caches, test leftovers and the signing key. It had grown to 33 GB (26 GB `rust-target`); cleaned to 2.7 GB on 2026-12-11.
  Test leftovers (`queue-webview-*`, `sandbox-*`, `*-smoke*`, `vm-*`) and `rust-target` can go any time. Keep `signing/` (the key), `release/`
  (signed releases for upgrade tests), `update-oem-fixture/` (the OEM package for `TestBinding`), `cargo/` (offline builds).
