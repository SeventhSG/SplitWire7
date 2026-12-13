; SplitWire7 installer. Build with build.ps1 -Release (needs Inno Setup 7).
; Installs for the current user only, no administrator prompt.

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#define AppName "SplitWire7"
#define AppExe "SplitWire7.exe"
#define Dist "..\dist"

[Setup]
AppId={{6E1B3F2A-7C1D-4E8F-9A55-53504C495457}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=SeventhSG
AppPublisherURL=https://github.com/SeventhSG/SplitWire7
AppSupportURL=https://github.com/SeventhSG/SplitWire7/issues
AppUpdatesURL=https://github.com/SeventhSG/SplitWire7/releases
AppCopyright=Copyright (c) 2026 SeventhSG
VersionInfoVersion={#AppVersion}
; Per-user: SplitWire7 writes small files next to itself, so it must live
; in a folder the user can write to (not Program Files).
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\{#AppName}
DisableDirPage=auto
DisableProgramGroupPage=yes
DefaultGroupName={#AppName}
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
WizardStyle=modern dynamic
SetupIconFile=..\app\assets\icon.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
LicenseFile=..\LICENSE
Compression=lzma2/max
SolidCompression=yes
OutputDir=..\release
OutputBaseFilename={#AppName}-{#AppVersion}-setup-x64
; Routed apps keep sw7hook64.dll loaded; Setup offers to close them.
CloseApplications=yes
RestartApplications=no

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked
Name: "startup"; Description: "Start SplitWire7 with Windows (in the tray)"; Flags: unchecked

[Files]
Source: "{#Dist}\SplitWire7.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Dist}\sw7hook64.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Dist}\sw7hook32.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Dist}\sw7-inject64.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Dist}\sw7-inject32.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
; Same value the app's "Start with Windows" menu item uses.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "SplitWire7"; ValueData: """{app}\{#AppExe}"" --tray"; Tasks: startup

[Run]
Filename: "{app}\{#AppExe}"; Description: "Open SplitWire7"; Flags: postinstall nowait skipifsilent

[UninstallRun]
Filename: "{app}\{#AppExe}"; Parameters: "--quit"; RunOnceId: "QuitApp"; Flags: runhidden waituntilterminated

[UninstallDelete]
Type: filesandordirs; Name: "{app}\attach"

[Code]
// Close a running SplitWire7 before files are replaced.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  if FileExists(ExpandConstant('{app}\{#AppExe}')) then
    Exec(ExpandConstant('{app}\{#AppExe}'), '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Result := '';
end;

// The app can enable "Start with Windows" on its own, so always remove it.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', 'SplitWire7');
end;
