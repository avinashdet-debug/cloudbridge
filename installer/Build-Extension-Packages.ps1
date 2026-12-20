param([string]$OutputDirectory)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
if (!$OutputDirectory) { $OutputDirectory = Join-Path $root "dist" }
New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
Add-Type -AssemblyName System.IO.Compression.FileSystem
foreach ($browser in 'chromium','firefox') {
    $folder = if ($browser -eq 'chromium') { 'extension' } else { 'extension-firefox' }
    $src = Join-Path $root $folder
    $manifest = Get-Content "$src/manifest.json" -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($manifest.description.Length -gt 132) { throw "Shorten the description for $browser" }
    $name = "cloudbridge-$browser-v$($manifest.version).zip"
    $target = Join-Path $OutputDirectory $name
    $temp = "$target.$([guid]::NewGuid()).tmp"
    $zip = [IO.Compression.ZipFile]::Open($temp, 'Create')
    try {
        foreach ($file in 'manifest.json','background.js','content.js','popup.html','popup.js','icons/icon16.png','icons/icon48.png','icons/icon128.png') {
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, (Join-Path $src $file), $file)
        }
    } finally {
        $zip.Dispose()
    }
    Move-Item -LiteralPath $temp -Destination $target -Force
    Write-Output "Packaged $target"
}
