param(
    [Parameter(Mandatory)][string]$Binary,
    [Parameter(Mandatory)][string]$LocalState,
    [string]$OemFixture,
    [string]$IncludeFixture,
    [string]$AppBinary,
    [string]$UpdateFixture,
    [switch]$Restart
)

$ErrorActionPreference = 'Stop'
$prefix = if ($Restart) { 'sandbox-restart-' } else { 'sandbox-binding-' }
$session = Join-Path $LocalState ($prefix + [guid]::NewGuid().ToString('N'))
$inputDir = Join-Path $session 'input'
$outputDir = Join-Path $session 'output'
$null = New-Item -ItemType Directory -Path $inputDir,$outputDir -Force
Copy-Item -LiteralPath $Binary -Destination (Join-Path $inputDir 'binding-test.exe')
if ($OemFixture) {
    $fixture = Get-Item -LiteralPath $OemFixture
    if (-not $fixture.PSIsContainer -or -not (Test-Path -LiteralPath (Join-Path $fixture.FullName 'rzs3lwi_00c1.inf') -PathType Leaf)) {
        throw 'Expected the verified Razer SoftwareComponent backup package.'
    }
    Copy-Item -LiteralPath $fixture.FullName -Destination (Join-Path $inputDir 'oem') -Recurse
    Copy-Item -LiteralPath $AppBinary -Destination (Join-Path $inputDir 'driver-updater.exe')
}
if ($IncludeFixture) {
    # Two signed packages whose INFs include in-box INFs (copied from the PC's driver store into .local, never committed).
    $include = Get-Item -LiteralPath $IncludeFixture
    foreach ($leaf in 'speakers\SteamStreamingSpeakers.inf', 'microphone\SteamStreamingMicrophone.inf') {
        if (-not $include.PSIsContainer -or -not (Test-Path -LiteralPath (Join-Path $include.FullName $leaf) -PathType Leaf)) {
            throw "Expected $leaf in the include fixture."
        }
    }
    if (-not $AppBinary) { throw 'The include test needs the elevated app binary (-AppBinary).' }
    Copy-Item -LiteralPath $include.FullName -Destination (Join-Path $inputDir 'include') -Recurse
    Copy-Item -LiteralPath $AppBinary -Destination (Join-Path $inputDir 'driver-updater.exe') -Force
}
if ($UpdateFixture) {
    if (-not $OemFixture) { throw 'An update test also needs the original OEM package.' }
    $extension = [IO.Path]::GetExtension($UpdateFixture).ToLowerInvariant()
    if ($extension -notin '.cab','.zip') { throw 'Expected a CAB or portable ZIP update fixture.' }
    Copy-Item -LiteralPath $UpdateFixture -Destination (Join-Path $inputDir "update$extension")
}
if ($Restart) {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'Invoke-SandboxRestartStep.ps1') -Destination (Join-Path $inputDir 'run.ps1')
} else {
# The restore point test needs System Protection on in the guest; what Windows reports about the points is kept in point.log before exit.txt.
$pointBefore = ''
$pointAfter = ''
$includeStep = ''
if ($IncludeFixture) {
    $includeStep = @"
    `$second = Start-Process -FilePath C:\BindingTest\binding-test.exe -ArgumentList 'restores_an_include_package_bound_by_a_compatible_id','--ignored','--nocapture' -Wait -PassThru -WindowStyle Hidden -RedirectStandardOutput C:\BindingResult\include.log -RedirectStandardError C:\BindingResult\include-error.log
    if (`$exitCode -eq 0) { `$exitCode = `$second.ExitCode }
"@
}
if ($OemFixture) {
    $pointBefore = "    try { Enable-ComputerRestore -Drive 'C:\' } catch { 'Enable-ComputerRestore: ' + `$_ | Set-Content C:\BindingResult\point.log }"
    $pointAfter = "    try { Get-ComputerRestorePoint | Format-List * | Out-File -Append -Encoding UTF8 C:\BindingResult\point.log } catch { 'Get-ComputerRestorePoint: ' + `$_ | Out-File -Append -Encoding UTF8 C:\BindingResult\point.log }"
}
@"
`$ErrorActionPreference = 'Stop'
`$env:DRIVERUPDATER_SANDBOX_BINDING = '1'
try {
$pointBefore
    `$process = Start-Process -FilePath C:\BindingTest\binding-test.exe -ArgumentList 'installs_and_rolls_back_a_single_virtual_device','--ignored','--nocapture' -Wait -PassThru -WindowStyle Hidden -RedirectStandardOutput C:\BindingResult\test.log -RedirectStandardError C:\BindingResult\error.log
$pointAfter
    `$exitCode = `$process.ExitCode
$includeStep
    Set-Content -LiteralPath C:\BindingResult\exit.txt -Value `$exitCode
} catch {
    Set-Content -LiteralPath C:\BindingResult\test.log -Value `$_
    Set-Content -LiteralPath C:\BindingResult\exit.txt -Value 1
}
"@ | Set-Content -LiteralPath (Join-Path $inputDir 'run.ps1') -Encoding UTF8
}

$inputXml = [Security.SecurityElement]::Escape($inputDir)
$outputXml = [Security.SecurityElement]::Escape($outputDir)
$config = Join-Path $session 'binding.wsb'
@"
<Configuration>
  <Networking>Disable</Networking>
  <VGpu>Disable</VGpu>
  <ClipboardRedirection>Disable</ClipboardRedirection>
  <AudioInput>Disable</AudioInput>
  <VideoInput>Disable</VideoInput>
  <PrinterRedirection>Disable</PrinterRedirection>
  <ProtectedClient>Enable</ProtectedClient>
  <MappedFolders>
    <MappedFolder><HostFolder>$inputXml</HostFolder><SandboxFolder>C:\BindingTest</SandboxFolder><ReadOnly>true</ReadOnly></MappedFolder>
    <MappedFolder><HostFolder>$outputXml</HostFolder><SandboxFolder>C:\BindingResult</SandboxFolder><ReadOnly>false</ReadOnly></MappedFolder>
  </MappedFolders>
  <LogonCommand><Command>powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\BindingTest\run.ps1</Command></LogonCommand>
</Configuration>
"@ | Set-Content -LiteralPath $config -Encoding UTF8

$exitFile = Join-Path $outputDir 'exit.txt'
$logFile = Join-Path $outputDir $(if ($Restart) { 'after.log' } else { 'test.log' })
# Windows Sandbox runs one instance and Uniinstaller's lab shares it. WindowsSandboxServer stays up with no sandbox open, so it is not listed.
$running = @(Get-Process -Name WindowsSandbox, WindowsSandboxClient, WindowsSandboxRemoteSession -ErrorAction SilentlyContinue)
if ($running.Count) {
    throw "Windows Sandbox is already running ($(($running | ForEach-Object Name | Sort-Object -Unique) -join ', ')): wait until it closes."
}
try {
    Start-Process -FilePath (Join-Path $env:windir 'System32/WindowsSandbox.exe') -ArgumentList ('"' + $config + '"') -WindowStyle Hidden
    $timeout = if ($Restart) { 120 } elseif ($IncludeFixture) { 480 } elseif ($OemFixture) { 300 } else { 90 }
    $deadline = [DateTime]::UtcNow.AddSeconds($timeout)
    while (-not (Test-Path -LiteralPath $exitFile -PathType Leaf)) {
        if ([DateTime]::UtcNow -ge $deadline) { throw "Windows Sandbox returned no result. Session: $session" }
        Start-Sleep -Milliseconds 500
    }
    if ($Restart) {
        foreach ($name in 'before.log','before-error.log','after-error.log','runner-error.txt') {
            $path = Join-Path $outputDir $name
            if (Test-Path -LiteralPath $path) { Get-Content -LiteralPath $path -Encoding UTF8 | Write-Host }
        }
        if ((Get-Content -LiteralPath $exitFile -Raw).Trim() -ne '0' -or
            -not (Select-String -LiteralPath (Join-Path $outputDir 'before.log') -Pattern 'remained pending' -Quiet) -or
            -not (Select-String -LiteralPath $logFile -Pattern 'confirmed after the guest restarted' -Quiet)) {
            throw "Sandbox restart test failed. Session: $session"
        }
    }
    $log = Get-Content -LiteralPath $logFile -Raw
    Write-Host $log
    $stderr = Join-Path $outputDir 'error.log'
    if (Test-Path -LiteralPath $stderr -PathType Leaf) {
        Get-Content -LiteralPath $stderr -Encoding UTF8 | Write-Host
    }
    if ((Get-Content -LiteralPath $exitFile -Raw).Trim() -ne '0' -or $log -notmatch 'test result: ok\. 1 passed;') {
        throw "Sandbox binding test failed. Session: $session"
    }
    if ($OemFixture -and $log -notmatch 'OEM backup restored:') {
        throw "Sandbox OEM restore did not run. Session: $session"
    }
    if ($IncludeFixture) {
        $includeLog = Get-Content -LiteralPath (Join-Path $outputDir 'include.log') -Raw
        Write-Host $includeLog
        $includeErrors = Join-Path $outputDir 'include-error.log'
        if (Test-Path -LiteralPath $includeErrors -PathType Leaf) { Get-Content -LiteralPath $includeErrors -Encoding UTF8 | Write-Host }
        if ($includeLog -notmatch 'test result: ok\. 1 passed;' -or $includeLog -notmatch 'Compatible-ID restore verified:') {
            throw "Sandbox include/compatible-ID test failed. Session: $session"
        }
    }
    $pointLog = Join-Path $outputDir 'point.log'
    if (Test-Path -LiteralPath $pointLog -PathType Leaf) {
        Write-Host 'Restore points in the guest (point.log):'
        Get-Content -LiteralPath $pointLog -Encoding UTF8 | Write-Host
    }
    if ($OemFixture -and $log -notmatch 'Restore point when protection is off: Some\(RestorePoint \{ outcome: Off') {
        throw "Sandbox restore with protection off did not report Off. Session: $session"
    }
    if ($OemFixture -and $log -notmatch 'Restore point before restore: Some\(RestorePoint \{ outcome: Created') {
        throw "Sandbox restore point was not created. Session: $session"
    }
    if ($UpdateFixture -and $log -notmatch 'Restore point before update:') {
        throw "Sandbox update did not report its restore point. Session: $session"
    }
    if ($UpdateFixture -and ($log -notmatch 'OEM update installed and rolled back:' -or $log -notmatch 'Windows inbox driver restored:')) {
        throw "Sandbox OEM update did not run. Session: $session"
    }
    if ($UpdateFixture -and $extension -eq '.cab') {
        $export = Join-Path $outputDir 'portable-update.zip'
        if (-not (Test-Path -LiteralPath $export -PathType Leaf)) { throw 'The verified portable export was not written.' }
        Write-Host "Portable update archive: $export"
    }
} finally {
    Get-CimInstance Win32_Process -Filter "Name = 'WindowsSandboxRemoteSession.exe'" | Where-Object {
        $_.CommandLine -and $_.CommandLine.TrimEnd().TrimEnd('"').EndsWith($config, [StringComparison]::OrdinalIgnoreCase)
    } | ForEach-Object { Stop-Process -Id $_.ProcessId -ErrorAction SilentlyContinue }
}
