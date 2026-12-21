#define MyAppName "CloudBridge"
#define MyAppVersion "0.9.5"
#define MyAppPublisher "Avinash V"
#define MyAppURL "https://github.com/avinashdet-debug/cloudbridge"
#define MyAppExeName "cloudbridge.exe"
#ifndef PayloadExe
#define PayloadExe "..\target\release\cloudbridge.exe"
#endif

[Setup]
#ifdef SmokeTest
AppId=CloudBridgeIsolatedSmokeTest
CreateUninstallRegKey=no
UsePreviousAppDir=no
#else
AppId={{8E3C2D6F-4B9A-4D7E-A1F2-9B5C3E7A1D04}
#endif
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
DefaultDirName={localappdata}\Programs\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=CloudBridge-Setup-v{#MyAppVersion}
SetupIconFile=cloudbridge.ico
UninstallDisplayIcon={app}\cloudbridge.ico
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
LicenseFile=..\LICENSE

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "autostart"; Description: "Start CloudBridge silently when Windows starts (recommended for browser capture)"; GroupDescription: "Startup:"
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Additional icons:"
Name: "magnetproto"; Description: "Register CloudBridge as handler for magnet: links (optional)"; GroupDescription: "Protocol integration:"; Flags: unchecked

[Files]
Source: "{#PayloadExe}"; DestDir: "{app}"; DestName: "{#MyAppExeName}"; Flags: ignoreversion
Source: "..\Start-CloudBridge-Hidden.vbs"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\Start-CloudBridge-Background.vbs"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\Start-CloudBridge.bat"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\config.example.toml"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "cloudbridge.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "Setup-Browser-Extensions.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\extension\*"; DestDir: "{app}\extension"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "..\extension-firefox\*"; DestDir: "{app}\extension-firefox"; Flags: ignoreversion recursesubdirs createallsubdirs

#ifndef SmokeTest
[Icons]
Name: "{autoprograms}\{#MyAppName}\{#MyAppName}"; Filename: "wscript.exe"; Parameters: """{app}\Start-CloudBridge-Hidden.vbs"""; WorkingDir: "{app}"; IconFilename: "{app}\cloudbridge.ico"; Comment: "Open CloudBridge Download Manager"
Name: "{autoprograms}\{#MyAppName}\Setup Browser Extensions"; Filename: "powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""{app}\Setup-Browser-Extensions.ps1"""; WorkingDir: "{app}"; IconFilename: "{app}\cloudbridge.ico"; Comment: "Detect installed browsers and open their extension pages"
Name: "{autoprograms}\{#MyAppName}\Chromium Extension (Chrome, Edge, Brave, Opera)"; Filename: "{app}\extension"; Comment: "Load unpacked folder in chrome://extensions"
Name: "{autoprograms}\{#MyAppName}\Firefox Extension"; Filename: "{app}\extension-firefox"; Comment: "Load temporary add-on in about:debugging"
Name: "{autoprograms}\{#MyAppName}\Uninstall {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "wscript.exe"; Parameters: """{app}\Start-CloudBridge-Hidden.vbs"""; WorkingDir: "{app}"; IconFilename: "{app}\cloudbridge.ico"; Comment: "Open CloudBridge Download Manager"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "CloudBridge"; ValueData: "wscript.exe ""{app}\Start-CloudBridge-Background.vbs"""; Flags: uninsdeletevalue; Tasks: autostart
Root: HKCU; Subkey: "Software\Classes\magnet"; ValueType: string; ValueName: ""; ValueData: "URL:Magnet Protocol"; Flags: uninsdeletekey; Tasks: magnetproto
Root: HKCU; Subkey: "Software\Classes\magnet"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""; Flags: uninsdeletekey; Tasks: magnetproto
Root: HKCU; Subkey: "Software\Classes\magnet\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" capture ""%1"""; Flags: uninsdeletekey; Tasks: magnetproto


[Run]
Filename: "wscript.exe"; Parameters: """{app}\Start-CloudBridge-Hidden.vbs"""; WorkingDir: "{app}"; Description: "Launch CloudBridge and check the extension in Chrome if installed"; Flags: postinstall skipifsilent; AfterInstall: ShowChromeSetup
Filename: "powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""{app}\Setup-Browser-Extensions.ps1"""; WorkingDir: "{app}"; Description: "Open the manual browser setup wizard (other browsers or troubleshooting)"; Flags: nowait postinstall skipifsilent unchecked

#endif

[Code]
#ifndef SmokeTest
procedure ShowChromeSetup();
var
  Browser, Url, Body: String;
  Request: Variant;
  I, Code, StatusCode: Integer;
  Ready: Boolean;
begin
  Browser := ExpandConstant('{localappdata}\Google\Chrome\Application\chrome.exe');
  if not FileExists(Browser) then Browser := ExpandConstant('{pf64}\Google\Chrome\Application\chrome.exe');
  if not FileExists(Browser) then Browser := ExpandConstant('{pf32}\Google\Chrome\Application\chrome.exe');
  if not FileExists(Browser) then Exit;
  Url := 'http://127.0.0.1:8787/chrome-setup';
  Ready := False;
  for I := 1 to 24 do
  begin
    try
      Request := CreateOleObject('WinHttp.WinHttpRequest.5.1');
      Request.SetTimeouts(500, 500, 500, 500);
      Request.SetProxy(1);
      Request.Open('GET', Url, False);
      Request.Option[6] := False;
      Request.Send();
      StatusCode := Request.Status;
      Body := Request.ResponseText;
      Ready := (StatusCode = 200) and (Pos('cloudbridge-ready', Body) > 0);
    except
      Ready := False;
    end;
    if Ready then Break;
    Sleep(250);
  end;
  if Ready then
    if ExecAsOriginalUser(Browser, Url, '', SW_SHOWNORMAL, ewNoWait, Code) then Exit;
  MsgBox('Exit older CloudBridge copies from the tray, start this installation and open ' + Url + ' in Chrome.', mbInformation, MB_OK);
end;

// Let Inno Setup's Restart Manager handle files in use during upgrades.
// Stop only the executable in this installation after uninstall is confirmed.
procedure StopInstalledApp();
var
  Code: Integer;
begin
  Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoProfile -NonInteractive -Command "Get-Process -Name cloudbridge -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq (Join-Path (Get-Location) ''cloudbridge.exe'') } | Stop-Process -Force"',
    ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, Code);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  LocalData: String;
  RoamingData: String;
begin
  if CurUninstallStep = usUninstall then StopInstalledApp();
  if CurUninstallStep = usPostUninstall then
  begin
    LocalData := ExpandConstant('{localappdata}\CloudBridge');
    RoamingData := ExpandConstant('{userappdata}\CloudBridge');
    // Always remove temporary app/dialog browser caches.
    DelTree(LocalData + '\app_window', True, True, True);
    DelTree(LocalData + '\confirm_window', True, True, True);
    // Offer optional full reset of settings & queue history (never deletes user downloads).
    if not UninstallSilent() then
    begin
      if MsgBox('Also remove saved CloudBridge settings, queue history, and host speed profiles?' + #13#10 + #13#10 +
                '(Your downloaded files in Downloads will NOT be deleted.)',
                mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      begin
        DeleteFile(RoamingData + '\config.toml');
        DeleteFile(LocalData + '\jobs.json');
        DeleteFile(LocalData + '\jobs.json.bak');
        DeleteFile(LocalData + '\host_profiles.json');
        DeleteFile(RoamingData + '\jobs.json');
        DeleteFile(RoamingData + '\host_profiles.json');
      end;
    end;
  end;
end;
#endif


