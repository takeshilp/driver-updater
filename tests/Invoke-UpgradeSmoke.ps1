param(
    [Parameter(Mandatory)][string]$LocalState,
    [Parameter(Mandatory)][ValidatePattern('\A\d+\.\d+\.\d+\z')][string]$FromVersion,
    [Parameter(Mandatory)][ValidatePattern('\A\d+\.\d+\.\d+\z')][string]$ToVersion
)

$ErrorActionPreference = 'Stop'
if ([version]$FromVersion -ge [version]$ToVersion) {
    throw 'The target release must be newer than the source release.'
}
$source = Join-Path $LocalState "release/public-$FromVersion"
if (!(Test-Path -LiteralPath $source -PathType Container)) { $source = Join-Path $LocalState "release/$FromVersion" }
$archive = Join-Path $source "DriverUpdater-$FromVersion-win-x64.zip"
if (!(Test-Path -LiteralPath $archive -PathType Leaf)) {
    throw "Source release archive missing at $archive."
}
$work = Join-Path $LocalState ('upgrade-smoke-' + [Guid]::NewGuid().ToString('N'))
$portable = Join-Path $work 'portable'
$oldExe = Join-Path $portable 'driver-updater.exe'
$newExe = Join-Path $portable "versions/$ToVersion/driver-updater.exe"
$marker = Join-Path $portable 'rust-active-version.txt'
$oldWorkDir = $env:DRIVERUPDATER_RUST_WORKDIR

function Wait-For($Check, [int]$Seconds, [string]$Failure) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        $result = & $Check
        if ($result) { return $result }
        Start-Sleep -Milliseconds 250
    } while ($timer.Elapsed.TotalSeconds -lt $Seconds)
    throw "$Failure. Test files: $work"
}

function Get-TestProcess($Path) {
    Get-CimInstance Win32_Process -Filter "Name = 'driver-updater.exe'" |
        Where-Object ExecutablePath -EQ $Path
}

Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
Expand-Archive -LiteralPath $archive -DestinationPath $portable
$env:DRIVERUPDATER_RUST_WORKDIR = Join-Path $work 'app-data'
try {
    $old = Start-Process -FilePath $oldExe -WorkingDirectory $portable -WindowStyle Hidden -PassThru
    $desktop = [System.Windows.Automation.AutomationElement]::RootElement
    $any = [System.Windows.Automation.Condition]::TrueCondition
    $yes = Wait-For {
        $windows = $desktop.FindAll([System.Windows.Automation.TreeScope]::Children, $any) |
            Where-Object { $_.Current.ProcessId -eq $old.Id -and $_.Current.ClassName -eq '#32770' }
        foreach ($window in $windows) {
            $items = @($window.FindAll([System.Windows.Automation.TreeScope]::Descendants, $any))
            if (!($items | Where-Object { $_.Current.Name -eq 'Обновление Driver Updater' })) { continue }
            if (!($items | Where-Object { $_.Current.Name.Contains("Доступна версия $ToVersion.") })) { continue }
            return $items | Where-Object { $_.Current.ClassName -eq 'Button' -and $_.Current.AutomationId -eq '6' } |
                Select-Object -First 1
        }
    } 60 "v$FromVersion did not offer v$ToVersion"
    $yes.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
    $new = Wait-For {
        if ((Test-Path -LiteralPath $marker -PathType Leaf) -and (Get-Content -LiteralPath $marker -Raw) -eq $ToVersion) {
            $processes = @(Get-TestProcess $newExe)
            if ($processes.Count -eq 1 -and $old.HasExited) { return $processes[0] }
        }
    } 90 "v$ToVersion did not become active"

    $installed = Get-Process -Id $new.ProcessId
    if (!$installed.CloseMainWindow() -or !$installed.WaitForExit(10000)) {
        throw "The updated instance did not close normally. Test files: $work"
    }
    $original = Start-Process -FilePath $oldExe -WorkingDirectory $portable -WindowStyle Hidden -PassThru
    $reopened = Wait-For {
        $processes = @(Get-TestProcess $newExe)
        if ($processes.Count -eq 1 -and $original.HasExited) { return $processes[0] }
    } 60 "Reopening the original launcher did not start v$ToVersion"
    if ($reopened.ProcessId -eq $new.ProcessId) { throw 'Expected a fresh process after reopening the original launcher.' }
    "v$FromVersion updated to v$ToVersion and reopened through the original launcher."
}
finally {
    $env:DRIVERUPDATER_RUST_WORKDIR = $oldWorkDir
    foreach ($path in @($oldExe, $newExe)) {
        Get-TestProcess $path | ForEach-Object { Stop-Process -Id $_.ProcessId -ErrorAction SilentlyContinue }
    }
}
