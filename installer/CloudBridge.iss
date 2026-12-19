#define MyAppName "CloudBridge"
#define MyAppVersion "0.5.0"
#define MyAppPublisher "Avinash V"
#define MyAppURL "https://github.com/avinashdet-debug/cloudbridge"
#define MyAppExeName "cloudbridge.exe"

[Setup]
AppId={{8E3C2D6F-4B9A-4D7E-A1F2-9B5C3E7A1D04}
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

[Files]
Source: "..\target\release\cloudbridge.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\Start-CloudBridge-Hidden.vbs"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\Start-CloudBridge-Background.vbs"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\Start-CloudBridge.bat"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\config.example.toml"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "cloudbridge.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\extension\*"; DestDir: "{app}\extension"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "..\extension-firefox\*"; DestDir: "{app}\extension-firefox"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\{#MyAppName}\{#MyAppName}"; Filename: "wscript.exe"; Parameters: """{app}\Start-CloudBridge-Hidden.vbs"""; WorkingDir: "{app}"; IconFilename: "{app}\cloudbridge.ico"; Comment: "Open CloudBridge Download Manager"
Name: "{autoprograms}\{#MyAppName}\Chromium Extension (Chrome, Edge, Brave, Opera)"; Filename: "{app}\extension"; Comment: "Load unpacked folder in chrome://extensions"
Name: "{autoprograms}\{#MyAppName}\Firefox Extension"; Filename: "{app}\extension-firefox"; Comment: "Load temporary add-on in about:debugging"
Name: "{autoprograms}\{#MyAppName}\Uninstall {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "wscript.exe"; Parameters: """{app}\Start-CloudBridge-Hidden.vbs"""; WorkingDir: "{app}"; IconFilename: "{app}\cloudbridge.ico"; Comment: "Open CloudBridge Download Manager"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "CloudBridge"; ValueData: "wscript.exe ""{app}\Start-CloudBridge-Background.vbs"""; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "wscript.exe"; Parameters: """{app}\Start-CloudBridge-Hidden.vbs"""; WorkingDir: "{app}"; Description: "Launch CloudBridge Download Manager now"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "taskkill.exe"; Parameters: "/F /IM cloudbridge.exe"; Flags: runhidden; RunOnceId: "StopCloudBridge"

[Code]
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  Exec('taskkill.exe', '/F /IM cloudbridge.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := '';
end;

function InitializeUninstall(): Boolean;
var
  ResultCode: Integer;
begin
  Exec('taskkill.exe', '/F /IM cloudbridge.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := True;
end;
