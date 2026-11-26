param(
    [ValidateSet('Build', 'Test', 'Run', 'Publish')]
    [string]$Action = 'Build',
    [switch]$LiveWindowsUpdate,
    [switch]$LivePackage
)

$ErrorActionPreference = 'Stop'
$workspace = $PSScriptRoot
$localState = Join-Path $workspace '.local'
$localTemp = Join-Path $localState 'tmp'
[void][IO.Directory]::CreateDirectory($localTemp)

$dotnet = Join-Path $localState 'dotnet/dotnet.exe'
if (-not (Test-Path -LiteralPath $dotnet -PathType Leaf)) {
    $dotnet = (Get-Command dotnet -CommandType Application).Source
}

$settings = @{
    DRIVERUPDATER_WORKDIR = (Join-Path $localState 'packages')
    DOTNET_CLI_HOME = $localState
    DOTNET_CLI_TELEMETRY_OPTOUT = '1'
    DOTNET_SKIP_FIRST_TIME_EXPERIENCE = '1'
    DOTNET_NOLOGO = '1'
    DOTNET_ADD_GLOBAL_TOOLS_TO_PATH = 'false'
    DOTNET_GENERATE_ASPNET_CERTIFICATE = 'false'
    DOTNET_CLI_WORKLOAD_UPDATE_NOTIFY_DISABLE = 'true'
    NUGET_PACKAGES = (Join-Path $localState 'nuget/packages')
    NUGET_HTTP_CACHE_PATH = (Join-Path $localState 'nuget/http')
    NUGET_PLUGINS_CACHE_PATH = (Join-Path $localState 'nuget/plugins')
    NUGET_SCRATCH = (Join-Path $localState 'nuget/scratch')
    TEMP = $localTemp
    TMP = $localTemp
}

$previous = @{}
foreach ($name in $settings.Keys) {
    $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
    [Environment]::SetEnvironmentVariable($name, $settings[$name], 'Process')
}

$appProject = Join-Path $workspace 'src/DriverUpdater.App/DriverUpdater.App.csproj'
$testProject = Join-Path $workspace 'tests/DriverUpdater.Inventory.Smoke/DriverUpdater.Inventory.Smoke.csproj'

Push-Location -LiteralPath $workspace
try {
    $sdkVersion = & $dotnet --version
    if ($LASTEXITCODE -ne 0 -or $sdkVersion -notlike '10.*') {
        throw 'The .NET 10 SDK is required. Use .local/dotnet or a .NET 10 installation on PATH.'
    }

    switch ($Action) {
        'Build' { & $dotnet build $appProject --configuration Release }
        'Test' {
            $testArgs = @($localTemp)
            if ($LiveWindowsUpdate) { $testArgs += '--live-update' }
            if ($LivePackage) { $testArgs += '--live-package' }
            & $dotnet run --project $testProject --configuration Release -- @testArgs
        }
        'Publish' { & (Join-Path $workspace 'release.ps1') $dotnet $appProject $localState }
        'Run' { & $dotnet run --project $appProject --configuration Release }
    }

    if ($LASTEXITCODE -ne 0) {
        throw "$Action failed with .NET exit code $LASTEXITCODE."
    }
}
finally {
    Pop-Location
    foreach ($name in $settings.Keys) {
        [Environment]::SetEnvironmentVariable($name, $previous[$name], 'Process')
    }
}
