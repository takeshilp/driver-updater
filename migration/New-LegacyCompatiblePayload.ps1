param(
    [Parameter(Mandatory = $true)]
    [string]$RustExecutable,
    [Parameter(Mandatory = $true)]
    [string]$OutputDirectory,
    [Parameter(Mandatory = $true)]
    [ValidatePattern('\A(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\z')]
    [string]$Version,
    [string]$Dotnet
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$local = Join-Path $repo '.local'
if (-not $Dotnet) {
    $Dotnet = Join-Path $local 'dotnet/dotnet.exe'
    if (-not (Test-Path -LiteralPath $Dotnet -PathType Leaf)) {
        $Dotnet = (Get-Command dotnet -CommandType Application).Source
    }
}

$rust = Get-Item -LiteralPath $RustExecutable
if ($rust.PSIsContainer -or $rust.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
    throw 'Expected a regular Rust executable.'
}

$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
[void][IO.Directory]::CreateDirectory($output)
$directory = Get-Item -LiteralPath $output
if ($directory.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint) -or
    (Get-ChildItem -LiteralPath $output -Force | Select-Object -First 1)) {
    throw 'Expected an empty payload directory.'
}

$bridge = Join-Path $PSScriptRoot 'DriverUpdater.LegacyBridge/DriverUpdater.LegacyBridge.csproj'
& $Dotnet publish $bridge --configuration Release --runtime win-x64 --self-contained true `
    --output $output "-p:Version=$Version" -p:PublishTrimmed=true -p:DebugType=None
if ($LASTEXITCODE -ne 0) { throw 'Legacy bootstrap publish failed.' }

foreach ($name in @('DriverUpdater.App.exe', 'DriverUpdater.App.dll', 'DriverUpdater.App.deps.json', 'DriverUpdater.App.runtimeconfig.json')) {
    if (-not (Test-Path -LiteralPath (Join-Path $output $name) -PathType Leaf)) {
        throw "Legacy bootstrap publish did not produce $name."
    }
}

Copy-Item -LiteralPath $rust.FullName -Destination (Join-Path $output 'driver-updater.exe')
[IO.File]::WriteAllText((Join-Path $output 'portable-release.flag'), "$Version`n")
