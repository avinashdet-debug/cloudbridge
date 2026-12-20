param([Parameter(Mandatory)][string]$Compiler)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$scratch = Join-Path ([IO.Path]::GetTempPath()) ("cb-test-" + [guid]::NewGuid().ToString())
$app = Join-Path $scratch 'CloudBridge Test'
New-Item -ItemType Directory -Path $scratch | Out-Null
& $Compiler /Q /DSmokeTest "/O$scratch" /FTestSetup "$root\installer\CloudBridge.iss"
if ($LASTEXITCODE) { throw "Test installer compilation failed" }
function Invoke-SetupTest([string]$File, [string]$Options) {
    $process = Start-Process -FilePath $File -ArgumentList "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART $Options" -WindowStyle Hidden -Wait -PassThru
    if ($process.ExitCode) { throw "$File exited with $($process.ExitCode)" }
}
foreach ($pass in 1,2) {
    Invoke-SetupTest "$scratch\TestSetup.exe" "/DIR=`"$app`" /TASKS=`"`""
    foreach ($name in 'cloudbridge.exe','extension\manifest.json','extension-firefox\manifest.json','Start-CloudBridge-Hidden.vbs','Setup-Browser-Extensions.ps1') {
        if (!(Test-Path -LiteralPath "$app\$name")) { throw "Missing $name" }
    }
    if ((Get-FileHash "$app\cloudbridge.exe").Hash -ne (Get-FileHash "$root\target\release\cloudbridge.exe").Hash) { throw 'Wrong installed binary' }
    & "$app\cloudbridge.exe" --version
    if ($LASTEXITCODE) { throw 'Installed binary failed' }
}
Set-Content -LiteralPath "$app\user-data.txt" -Value 'preserve'
Invoke-SetupTest "$app\unins000.exe" ''
if ((Test-Path -LiteralPath "$app\cloudbridge.exe") -or (Get-Content -LiteralPath "$app\user-data.txt") -ne 'preserve') { throw 'Uninstall failed' }
Write-Output 'Isolated setup, reinstall, launch and uninstall passed.'
Remove-Item -LiteralPath "$app\user-data.txt","$scratch\TestSetup.exe"
if (!(Get-ChildItem -LiteralPath $app -Force)) { Remove-Item -LiteralPath $app }
if (!(Get-ChildItem -LiteralPath $scratch -Force)) { Remove-Item -LiteralPath $scratch }
