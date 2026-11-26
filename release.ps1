param(
    [Parameter(Mandatory = $true)]
    [string]$Dotnet,
    [Parameter(Mandatory = $true)]
    [string]$Project,
    [Parameter(Mandatory = $true)]
    [string]$LocalState
)

$ErrorActionPreference = 'Stop'
$projectXml = [xml][IO.File]::ReadAllText($Project)
$version = $projectXml.Project.PropertyGroup.Version
if ($version -notmatch '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$') {
    throw 'Expected a three-part release version in DriverUpdater.App.csproj.'
}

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
    & $Dotnet publish $Project --configuration Release --runtime win-x64 --self-contained true --output $staging
    if ($LASTEXITCODE -ne 0) { throw '.NET publish failed.' }

    [IO.File]::WriteAllText((Join-Path $staging 'portable-release.flag'), "$version`n")
    $executable = Join-Path $staging 'DriverUpdater.App.exe'
    if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
        throw 'The portable release executable was not built.'
    }
    $productVersion = (Get-Item -LiteralPath $executable).VersionInfo.ProductVersion
    if ($productVersion -notmatch ('^' + [regex]::Escape($version) + '(?:\+.*)?$')) {
        throw "Build version does not match $version."
    }

    Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::Open($partialArchive, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($file in (Get-ChildItem -LiteralPath $staging -Recurse -File -Force | Sort-Object FullName)) {
            $entry = $file.FullName.Substring($staging.Length + 1).Replace('\', '/')
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                $zip, $file.FullName, $entry, [IO.Compression.CompressionLevel]::Optimal)
        }
    }
    finally {
        $zip.Dispose()
    }
    $details = [ordered]@{
        version = $version
        asset = $archiveName
        sha256 = (Get-FileHash -LiteralPath $partialArchive -Algorithm SHA256).Hash
        size = (Get-Item -LiteralPath $partialArchive).Length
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
