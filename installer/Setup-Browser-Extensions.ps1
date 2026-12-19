# Detects installed browsers on Windows, copies the right CloudBridge extension path
# to clipboard, and optionally opens each browser's extensions page for 1-step enabling.
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

$appDir = $PSScriptRoot
$chromiumDir = Join-Path $appDir "extension"
$firefoxManifest = Join-Path $appDir "extension-firefox\manifest.json"

$browsers = @(
  @{ Name = "Google Chrome";   Exe = "$env:ProgramFiles\Google\Chrome\Application\chrome.exe";         Alt = "${env:ProgramFiles(x86)}\Google\Chrome\Application\chrome.exe";         Page = "chrome://extensions";  Kind = "chromium" },
  @{ Name = "Microsoft Edge";  Exe = "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe"; Alt = "$env:ProgramFiles\Microsoft\Edge\Application\msedge.exe";                Page = "edge://extensions";    Kind = "chromium" },
  @{ Name = "Brave";           Exe = "$env:ProgramFiles\BraveSoftware\Brave-Browser\Application\brave.exe"; Alt = "$env:LOCALAPPDATA\BraveSoftware\Brave-Browser\Application\brave.exe"; Page = "brave://extensions";   Kind = "chromium" },
  @{ Name = "Opera";           Exe = "$env:LOCALAPPDATA\Programs\Opera\opera.exe";                     Alt = "$env:LOCALAPPDATA\Programs\Opera GX\opera.exe";                      Page = "opera://extensions";   Kind = "chromium" },
  @{ Name = "Vivaldi";         Exe = "$env:LOCALAPPDATA\Vivaldi\Application\vivaldi.exe";              Alt = "$env:ProgramFiles\Vivaldi\Application\vivaldi.exe";                  Page = "vivaldi://extensions"; Kind = "chromium" },
  @{ Name = "Mozilla Firefox"; Exe = "$env:ProgramFiles\Mozilla Firefox\firefox.exe";                  Alt = "${env:ProgramFiles(x86)}\Mozilla Firefox\firefox.exe";               Page = "about:debugging#/runtime/this-firefox"; Kind = "firefox" }
)

$detected = @()
foreach ($b in $browsers) {
  $path = if (Test-Path $b.Exe) { $b.Exe } elseif (Test-Path $b.Alt) { $b.Alt } else { $null }
  if ($path) {
    $detected += [PSCustomObject]@{ Name = $b.Name; Exe = $path; Page = $b.Page; Kind = $b.Kind }
  }
}

$form = New-Object System.Windows.Forms.Form
$form.Text = "CloudBridge — Browser Extension Setup"
$form.Size = New-Object System.Drawing.Size(520, (185 + [Math]::Max(1, $detected.Count) * 44))
$form.StartPosition = "CenterScreen"
$form.FormBorderStyle = "FixedDialog"
$form.MaximizeBox = $false
$form.BackColor = [System.Drawing.Color]::FromArgb(12, 18, 32)
$form.ForeColor = [System.Drawing.Color]::FromArgb(241, 245, 249)

$title = New-Object System.Windows.Forms.Label
$title.Text = "Enable CloudBridge in your installed browsers"
$title.Font = New-Object System.Drawing.Font("Segoe UI", 12, [System.Drawing.FontStyle]::Bold)
$title.Location = New-Object System.Drawing.Point(18, 16)
$title.Size = New-Object System.Drawing.Size(470, 26)
$form.Controls.Add($title)

$hint = New-Object System.Windows.Forms.Label
$hint.Text = "Click a browser below to copy the extension path and open its Extensions page.`r`n(Chromium: turn ON Developer mode -> Load unpacked -> Paste path.`r`nFirefox: Load Temporary Add-on -> select manifest.json.)"
$hint.Font = New-Object System.Drawing.Font("Segoe UI", 8.5)
$hint.ForeColor = [System.Drawing.Color]::FromArgb(148, 163, 184)
$hint.Location = New-Object System.Drawing.Point(18, 46)
$hint.Size = New-Object System.Drawing.Size(475, 48)
$form.Controls.Add($hint)

$y = 104
if ($detected.Count -eq 0) {
  $none = New-Object System.Windows.Forms.Label
  $none.Text = "No supported browsers detected automatically. Extension folders are in:`r`n$chromiumDir"
  $none.Location = New-Object System.Drawing.Point(18, $y)
  $none.Size = New-Object System.Drawing.Size(475, 40)
  $form.Controls.Add($none)
} else {
  foreach ($b in $detected) {
    $btn = New-Object System.Windows.Forms.Button
    $btn.Text = "Open $($b.Name) Extensions  (copies path)"
    $btn.Location = New-Object System.Drawing.Point(18, $y)
    $btn.Size = New-Object System.Drawing.Size(468, 34)
    $btn.FlatStyle = "Flat"
    $btn.BackColor = [System.Drawing.Color]::FromArgb(26, 36, 56)
    $btn.ForeColor = [System.Drawing.Color]::FromArgb(241, 245, 249)
    $btn.Tag = $b
    $btn.Add_Click({
      param($sender, $e)
      $info = $sender.Tag
      $clip = if ($info.Kind -eq "firefox") { $firefoxManifest } else { $chromiumDir }
      [System.Windows.Forms.Clipboard]::SetText($clip)
      Start-Process -FilePath $info.Exe -ArgumentList $info.Page
      $sender.Text = "Opened $($info.Name) — path copied to clipboard!"
      $sender.BackColor = [System.Drawing.Color]::FromArgb(16, 105, 76)
    })
    $form.Controls.Add($btn)
    $y += 42
  }
}

$closeBtn = New-Object System.Windows.Forms.Button
$closeBtn.Text = "Done"
$closeBtn.Size = New-Object System.Drawing.Size(96, 30)
$closeBtn.Location = New-Object System.Drawing.Point(390, ($form.ClientSize.Height - 44))
$closeBtn.FlatStyle = "Flat"
$closeBtn.BackColor = [System.Drawing.Color]::FromArgb(56, 189, 248)
$closeBtn.ForeColor = [System.Drawing.Color]::FromArgb(4, 18, 31)
$closeBtn.Add_Click({ $form.Close() })
$form.Controls.Add($closeBtn)

[void]$form.ShowDialog()
