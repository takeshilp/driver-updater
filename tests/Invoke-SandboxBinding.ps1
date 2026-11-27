param(
    [Parameter(Mandatory)][string]$Binary,
    [Parameter(Mandatory)][string]$LocalState,
    [string]$OemFixture,
    [string]$AppBinary,
    [string]$UpdateFixture
)

$ErrorActionPreference = 'Stop'
$session = Join-Path $LocalState ('sandbox-binding-' + [guid]::NewGuid().ToString('N'))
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
if ($UpdateFixture) {
    if (-not $OemFixture) { throw 'An update test also needs the original OEM package.' }
    Copy-Item -LiteralPath $UpdateFixture -Destination (Join-Path $inputDir 'update.cab')
}
@"
`$ErrorActionPreference = 'Stop'
`$env:DRIVERUPDATER_SANDBOX_BINDING = '1'
try {
    `$process = Start-Process -FilePath C:\BindingTest\binding-test.exe -ArgumentList 'installs_and_rolls_back_a_single_virtual_device','--ignored','--nocapture' -Wait -PassThru -WindowStyle Hidden -RedirectStandardOutput C:\BindingResult\test.log -RedirectStandardError C:\BindingResult\error.log
    Set-Content -LiteralPath C:\BindingResult\exit.txt -Value `$process.ExitCode
} catch {
    Set-Content -LiteralPath C:\BindingResult\test.log -Value `$_
    Set-Content -LiteralPath C:\BindingResult\exit.txt -Value 1
}
"@ | Set-Content -LiteralPath (Join-Path $inputDir 'run.ps1') -Encoding UTF8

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
$logFile = Join-Path $outputDir 'test.log'
try {
    Start-Process -FilePath (Join-Path $env:windir 'System32/WindowsSandbox.exe') -ArgumentList ('"' + $config + '"') -WindowStyle Hidden
    $deadline = [DateTime]::UtcNow.AddSeconds(90)
    while (-not (Test-Path -LiteralPath $exitFile -PathType Leaf)) {
        if ([DateTime]::UtcNow -ge $deadline) { throw "Windows Sandbox returned no result. Session: $session" }
        Start-Sleep -Milliseconds 500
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
    if ($UpdateFixture -and ($log -notmatch 'OEM update installed and rolled back:' -or $log -notmatch 'Windows inbox driver restored:')) {
        throw "Sandbox OEM update did not run. Session: $session"
    }
} finally {
    Get-CimInstance Win32_Process -Filter "Name = 'WindowsSandboxRemoteSession.exe'" | Where-Object {
        $_.CommandLine -and $_.CommandLine.TrimEnd().TrimEnd('"').EndsWith($config, [StringComparison]::OrdinalIgnoreCase)
    } | ForEach-Object { Stop-Process -Id $_.ProcessId -ErrorAction SilentlyContinue }
}
