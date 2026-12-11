param(
    [ValidateSet('Build', 'Test', 'Clippy', 'Run', 'Check', 'Publish', 'TestBinding', 'TestRestart', 'TestUpgrade', 'TestPortable', 'TestLocalUpgrade')]
    [string]$Action = 'Build',
    [string]$OemFixture,
    [string]$UpdateFixture,
    [string]$FromVersion,
    [string]$ToVersion
)

$ErrorActionPreference = 'Stop'
$local = Join-Path $PSScriptRoot '.local'
$settings = @{
    CARGO_HOME = (Join-Path $local 'cargo')
    CARGO_TARGET_DIR = (Join-Path $local 'rust-target')
    DRIVERUPDATER_RUST_WORKDIR = (Join-Path $local 'rust-data')
    DOTNET_CLI_HOME = $local
    DOTNET_CLI_TELEMETRY_OPTOUT = '1'
    DOTNET_GENERATE_ASPNET_CERTIFICATE = 'false'
    DOTNET_CLI_WORKLOAD_UPDATE_NOTIFY_DISABLE = 'true'
    NUGET_PACKAGES = (Join-Path $local 'nuget/packages')
    NUGET_HTTP_CACHE_PATH = (Join-Path $local 'nuget/http')
    NUGET_PLUGINS_CACHE_PATH = (Join-Path $local 'nuget/plugins')
    NUGET_SCRATCH = (Join-Path $local 'nuget/scratch')
    TEMP = (Join-Path $local 'tmp')
    TMP = (Join-Path $local 'tmp')
}
if ($Action -in 'Publish', 'TestPortable', 'TestLocalUpgrade') {
    $version = ([IO.File]::ReadAllText((Join-Path $PSScriptRoot 'src-tauri/tauri.conf.json')) | ConvertFrom-Json).version
}
if ($Action -in 'TestPortable', 'TestLocalUpgrade') {
    $fixture = Join-Path $local "release/$version"
    foreach ($asset in @("DriverUpdater-$version-win-x64.zip", 'updater-win-x64.manifest.json', 'updater-win-x64.manifest.sig')) {
        if (!(Test-Path -LiteralPath (Join-Path $fixture $asset) -PathType Leaf)) {
            throw "Signed release asset missing: $asset. Build the local release with dev.ps1 Publish."
        }
    }
    $settings.DRIVERUPDATER_RUST_WORKDIR = ''
    $settings.DRIVERUPDATER_RELEASE_FIXTURE = $fixture
}
if ($Action -eq 'TestLocalUpgrade') {
    if ($FromVersion -notmatch '\A\d+\.\d+\.\d+\z' -or [version]$FromVersion -ge [version]$version) {
        throw 'Specify an older source release with -FromVersion.'
    }
    $sourceFixture = Join-Path $local "release/public-$FromVersion"
    if (!(Test-Path -LiteralPath $sourceFixture -PathType Container)) {
        $sourceFixture = Join-Path $local "release/$FromVersion"
    }
    foreach ($asset in @("DriverUpdater-$FromVersion-win-x64.zip", 'updater-win-x64.manifest.json', 'updater-win-x64.manifest.sig')) {
        if (!(Test-Path -LiteralPath (Join-Path $sourceFixture $asset) -PathType Leaf)) {
            throw "Signed source asset missing at $(Join-Path $sourceFixture $asset)."
        }
    }
    $settings.DRIVERUPDATER_PREVIOUS_RELEASE_FIXTURE = $sourceFixture
}
$previous = @{}
foreach ($name in $settings.Keys) {
    $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
    if ([IO.Path]::IsPathRooted($settings[$name])) {
        [void][IO.Directory]::CreateDirectory($settings[$name])
    }
    [Environment]::SetEnvironmentVariable($name, $settings[$name], 'Process')
}
$manifest = Join-Path $PSScriptRoot 'src-tauri/Cargo.toml'
# Windows PowerShell 5.1 turns redirected native stderr into terminating errors under 'Stop'; cargo exit codes are checked explicitly.
$ErrorActionPreference = 'Continue'
try {
    switch ($Action) {
        'Build' { cargo build --locked --manifest-path $manifest }
        'Test' { cargo test --locked --manifest-path $manifest }
        'Clippy' { cargo clippy --locked --manifest-path $manifest --all-targets -- -D warnings }
        'TestPortable' {
            cargo test --locked --manifest-path $manifest activates_a_signed_portable_release_only_after_startup -- --ignored --nocapture
        }
        'TestLocalUpgrade' {
            cargo test --offline --locked --manifest-path $manifest upgrades_a_signed_portable_release_locally -- --ignored --nocapture
        }
        'TestUpgrade' {
            & (Join-Path $PSScriptRoot 'tests/Invoke-UpgradeSmoke.ps1') -LocalState $local -FromVersion $FromVersion -ToVersion $ToVersion
            return
        }
        { $_ -in 'TestBinding', 'TestRestart' } {
            $artifacts = cargo test --locked --manifest-path $manifest --no-run --message-format=json
            if ($LASTEXITCODE -ne 0) { throw 'Rust sandbox test build failed.' }
            $binary = ($artifacts | ConvertFrom-Json | Where-Object {
                $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'driver-updater' -and $_.profile.test
            }).executable
            if (-not $binary -or @($binary).Count -ne 1) { throw 'Rust sandbox test executable was not found.' }
            if ($Action -eq 'TestRestart') {
                & (Join-Path $PSScriptRoot 'tests/Invoke-SandboxBinding.ps1') -Binary $binary -LocalState $local -Restart
                break
            }
            $appBinary = $null
            if ($OemFixture) {
                cargo build --locked --release --features tauri/custom-protocol --manifest-path $manifest
                if ($LASTEXITCODE -ne 0) { throw 'Rust recovery helper build failed.' }
                $appBinary = Join-Path $settings.CARGO_TARGET_DIR 'release/driver-updater.exe'
            }
            & (Join-Path $PSScriptRoot 'tests/Invoke-SandboxBinding.ps1') -Binary $binary -LocalState $local -OemFixture $OemFixture -AppBinary $appBinary -UpdateFixture $UpdateFixture
        }
        'Run' { cargo run --locked --manifest-path $manifest }
        'Check' { cargo check --locked --manifest-path $manifest }
        'Publish' {
            cargo build --locked --release --features tauri/custom-protocol --manifest-path $manifest
            if ($LASTEXITCODE -ne 0) { throw 'Rust release build failed.' }
            $binary = Join-Path $settings.CARGO_TARGET_DIR 'release/driver-updater.exe'
            & (Join-Path $PSScriptRoot 'release.ps1') -RustBinary $binary -Version $version -LocalState $local
        }
    }
    if ($LASTEXITCODE -ne 0) { throw "Cargo $Action failed ($LASTEXITCODE)." }
}
finally {
    foreach ($name in $settings.Keys) {
        # $null would reach .NET as "" and leave an empty variable behind; [NullString] removes it.
        $value = if ($null -eq $previous[$name]) { [NullString]::Value } else { $previous[$name] }
        [Environment]::SetEnvironmentVariable($name, $value, 'Process')
    }
}
