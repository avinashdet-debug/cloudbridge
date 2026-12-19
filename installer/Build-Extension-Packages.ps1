# Builds official store-upload packages for:
# - Chrome Web Store / Edge Add-ons / Brave / Opera (cloudbridge-chromium-v<ver>.zip)
# - Mozilla Firefox AMO (cloudbridge-firefox-v<ver>.xpi)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$ver = (Get-Content "$root\extension\manifest.json" -Raw | ConvertFrom-Json).version
$outDir = "$root\dist"
New-Item -ItemType Directory -Path $outDir -Force | Out-Null

$chromZip = "$outDir\cloudbridge-chromium-v$ver.zip"
if (Test-Path $chromZip) { Remove-Item $chromZip -Force }
Compress-Archive -Path "$root\extension\*" -DestinationPath $chromZip -Force
Write-Output "Created Chromium store package: $chromZip"

$ffXpi = "$outDir\cloudbridge-firefox-v$ver.xpi"
$ffZip = "$outDir\cloudbridge-firefox-v$ver.zip"
if (Test-Path $ffXpi) { Remove-Item $ffXpi -Force }
if (Test-Path $ffZip) { Remove-Item $ffZip -Force }
Compress-Archive -Path "$root\extension-firefox\*" -DestinationPath $ffZip -Force
Rename-Item -Path $ffZip -NewName "cloudbridge-firefox-v$ver.xpi"
Write-Output "Created Firefox AMO package:    $ffXpi"
