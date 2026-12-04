$ErrorActionPreference = 'Stop'
if ($env:USERNAME -ne 'WDAGUtilityAccount') { throw 'Expected an isolated Windows Sandbox user.' }

$output = 'C:\BindingResult'
$runner = 'C:\DriverUpdaterRestartRunner'
$fixture = 'C:\DriverUpdaterRestartWork\fixture.json'
$binary = Join-Path $runner 'binding-test.exe'
$testArguments = 'reconciles_the_same_record_after_a_sandbox_restart','--ignored','--nocapture'
$deadline = [DateTime]::UtcNow.AddSeconds(35)
while (-not (Test-Path -LiteralPath $output -PathType Container)) {
    if ([DateTime]::UtcNow -gt $deadline) { throw 'Cannot find the guest output folder.' }
    Start-Sleep -Milliseconds 250
}

try {
    if (Test-Path -LiteralPath $fixture -PathType Leaf) {
        try {
            $lock = [IO.File]::Open((Join-Path $output 'after-started'), [IO.FileMode]::CreateNew)
            $lock.Dispose()
        } catch [IO.IOException] { exit 0 }
        $process = Start-Process -FilePath $binary -ArgumentList $testArguments -WindowStyle Hidden -Wait -PassThru `
            -RedirectStandardOutput (Join-Path $output 'after.log') -RedirectStandardError (Join-Path $output 'after-error.log')
        Set-Content -LiteralPath (Join-Path $output 'exit.txt') -Value $process.ExitCode
        exit $process.ExitCode
    }
    if (Test-Path -LiteralPath (Join-Path $output 'before.log')) { throw 'Guest lost fixture state across restart.' }
    $null = New-Item -ItemType Directory -Path $runner -Force
    Copy-Item -LiteralPath 'C:\BindingTest\run.ps1' -Destination (Join-Path $runner 'run.ps1')
    Copy-Item -LiteralPath 'C:\BindingTest\binding-test.exe' -Destination $binary
    $process = Start-Process -FilePath $binary -ArgumentList $testArguments -WindowStyle Hidden -Wait -PassThru `
        -RedirectStandardOutput (Join-Path $output 'before.log') -RedirectStandardError (Join-Path $output 'before-error.log')
    if ($process.ExitCode -ne 0) {
        Set-Content -LiteralPath (Join-Path $output 'runner-error.txt') -Value "Pre-restart guest test failed with $($process.ExitCode)."
        Set-Content -LiteralPath (Join-Path $output 'exit.txt') -Value $process.ExitCode
        exit $process.ExitCode
    }

    $key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\RunOnce'
    if (-not (Test-Path -LiteralPath $key)) { $null = New-Item -Path $key }
    $null = New-ItemProperty -Path $key -Name 'DriverUpdaterRestartCheck' `
        -Value 'powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\DriverUpdaterRestartRunner\run.ps1' -Force
    Restart-Computer -Force
} catch {
    $_ | Out-String | Set-Content -LiteralPath (Join-Path $output 'runner-error.txt')
    Set-Content -LiteralPath (Join-Path $output 'exit.txt') -Value 1
}
