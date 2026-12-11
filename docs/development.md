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
| Unit | `.\dev.ps1 Test` | ~1 min cold; 63 pass, 6 ignored (2026-12-11) |
| Lint | `.\dev.ps1 Clippy` | `-D warnings`, also in CI |
| UI | build with `--features tauri/custom-protocol`, then `node tests/queue-webview.mjs` | Launches the debug exe hidden with a CDP port, fakes Tauri calls for destructive paths, ~5 s. Leaves `.local/queue-webview-*` |
| Driver install/rollback | `.\dev.ps1 TestBinding [-OemFixture <dir> -UpdateFixture <cab/zip>]` | Windows Sandbox only, synthetic device; leaves `.local/sandbox-binding-*`. With `-OemFixture` it also makes a real restore point (`docs/restore-point.md`); host timeout 300 s |
| Restart recovery | `.\dev.ps1 TestRestart` | Windows Sandbox |
| Portable self-update | `.\dev.ps1 Publish`, then `TestPortable` / `TestLocalUpgrade -FromVersion x.y.z` / `TestUpgrade` | Needs signed release assets in `.local/release/<version>` |
| Performance | `node tests/queue-webview.mjs --inventory-performance`, `--queue-performance`, `--windows-update-performance` | Live, read-only |

The ignored unit tests are the sandbox, portable-upgrade and live GitHub release tests; run them only through `dev.ps1`.

## Release
1. Bump the version in `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`, `src-tauri/tauri.conf.json`.
2. `.\dev.ps1 Publish`: release build, `migration/New-LegacyCompatiblePayload.ps1` (a .NET launcher so pre-Rust portable builds can update),
   ZIP, manifest with archive and payload SHA-256, ECDSA P-256 signature by OpenSSL with `.local/signing/update-key.pem`.
   The public key is `KEY` in `src-tauri/src/self_update.rs`.
3. Upload `DriverUpdater-<v>-win-x64.zip`, `updater-win-x64.manifest.json`, `.sig` to a GitHub release of `takeshilp/driver-updater`: the owner does this.

## CI
`.github/workflows/windows.yml`: `node --check ui/app.js`, `dev.ps1 Test`, `dev.ps1 Clippy`, custom-protocol build, `node tests/queue-webview.mjs`.

## Conventions
- One feature per commit, Codex style: "<What changed> in X.Y.Z" when the version is bumped.
- `.local/` (ignored) holds caches, test leftovers and the signing key. It had grown to 33 GB (26 GB `rust-target`); cleaned to 2.7 GB on 2026-12-11.
  Test leftovers (`queue-webview-*`, `sandbox-*`, `*-smoke*`, `vm-*`) and `rust-target` can go any time. Keep `signing/` (the key), `release/`
  (signed releases for upgrade tests), `update-oem-fixture/` (the OEM package for `TestBinding`), `cargo/`, `dotnet/`, `nuget/` (offline builds, `Publish`).
- `migration/` is still used by `Publish`; its `.local` cache is re-downloaded on demand.
