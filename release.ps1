param(
    [Parameter(Mandatory = $true)]
    [string]$RustBinary,
    [Parameter(Mandatory = $true)]
    [ValidatePattern('\A(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\z')]
    [string]$Version,
    [Parameter(Mandatory = $true)]
    [string]$LocalState
)

$ErrorActionPreference = 'Stop'
$openssl = Get-Command openssl -ErrorAction SilentlyContinue
$signer = if ($openssl) { $openssl.Source } else { 'C:/Program Files/Git/usr/bin/openssl.exe' }
$key = Join-Path $LocalState 'signing/update-key.pem'
if (-not (Test-Path -LiteralPath $key -PathType Leaf)) {
    throw 'Missing local portable release signing key.'
}
if (-not (Test-Path -LiteralPath $signer -PathType Leaf)) {
    throw 'OpenSSL is required to sign the manifest.'
}

$output = Join-Path $LocalState "release/$version"
[void][IO.Directory]::CreateDirectory($output)
$staging = Join-Path $output ('publish-' + [Guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($staging)
$archiveName = "DriverUpdater-$version-win-x64.zip"
$archive = Join-Path $output $archiveName
$manifest = Join-Path $output 'updater-win-x64.manifest.json'
$signature = Join-Path $output 'updater-win-x64.manifest.sig'
$partialArchive = "$archive.tmp"
$partialManifest = "$manifest.tmp"
$partialSignature = "$signature.tmp"

try {
    $rust = Get-Item -LiteralPath $RustBinary
    if ($rust.PSIsContainer -or $rust.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) { throw 'Expected a regular Rust executable.' }
    Copy-Item -LiteralPath $rust.FullName -Destination (Join-Path $staging 'driver-updater.exe')
    [IO.File]::WriteAllText((Join-Path $staging 'portable-release.flag'), "$Version`n")
    Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
    $files = [Collections.Generic.SortedDictionary[string,string]]::new([StringComparer]::Ordinal)
    foreach ($file in (Get-ChildItem -LiteralPath $staging -Recurse -File -Force)) {
        $files.Add($file.FullName.Substring($staging.Length + 1).Replace('\', '/'), $file.FullName)
    }
    $payload = [Text.StringBuilder]::new()
    $zip = [IO.Compression.ZipFile]::Open($partialArchive, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($file in $files.GetEnumerator()) {
            $hash = (Get-FileHash -LiteralPath $file.Value -Algorithm SHA256).Hash.ToLowerInvariant()
            [void]$payload.Append("$($file.Key)`n$hash`n")
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                $zip, $file.Value, $file.Key, [IO.Compression.CompressionLevel]::Optimal)
        }
    }
    finally {
        $zip.Dispose()
    }
    $sha = [Security.Cryptography.SHA256]::Create()
    try { $payloadHash = [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($payload.ToString()))).Replace('-', '') }
    finally { $sha.Dispose() }
    $details = [ordered]@{
        version = $version
        asset = $archiveName
        sha256 = (Get-FileHash -LiteralPath $partialArchive -Algorithm SHA256).Hash
        size = (Get-Item -LiteralPath $partialArchive).Length
        payloadSha256 = $payloadHash
    }
    [IO.File]::WriteAllText($partialManifest, ($details | ConvertTo-Json -Compress))
    & $signer dgst -sha256 -sign $key -out $partialSignature $partialManifest
    if ($LASTEXITCODE -ne 0) { throw 'Manifest signing failed.' }

    foreach ($file in @($archive, $manifest, $signature)) {
        Move-Item -LiteralPath "$file.tmp" -Destination $file -Force
    }
    Get-Item -LiteralPath $archive, $manifest, $signature | Select-Object Name, Length
}
finally {
    foreach ($file in @($partialArchive, $partialManifest, $partialSignature)) {
        if (Test-Path -LiteralPath $file -PathType Leaf) { Remove-Item -LiteralPath $file }
    }
    $resolved = (Resolve-Path -LiteralPath $staging).ProviderPath
    if ($resolved -ne $staging -or
        -not $resolved.StartsWith($output + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -or
        (Get-Item -LiteralPath $resolved).Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
        throw 'Unexpected portable release staging path.'
    }
    Remove-Item -LiteralPath $resolved -Recurse
}
