; Per-user installer. Never asks for administrator rights.
#define AppVer "0.1.0-alpha"
[Setup]
AppId={{6E0C7B5E-3C0B-4C39-9C53-7C1F4B1C11A9}
AppName=Clippa
AppVersion={#AppVer}
AppVerName=Clippa {#AppVer}
AppPublisher=Clippa project
VersionInfoVersion=0.1.0.0
DefaultDirName={localappdata}\Programs\Clippa
DisableProgramGroupPage=yes
DisableDirPage=auto
DefaultGroupName=Clippa
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir=..\dist
OutputBaseFilename=Clippa-{#AppVer}-setup-x64
SetupIconFile=..\assets\clippa.ico
UninstallDisplayIcon={app}\clippa.exe
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=no
RestartApplications=no

[Tasks]
Name: autostart; Description: "Start Clippa when I sign in"
Name: desktopicon; Description: "Create a desktop shortcut"; Flags: unchecked

[Files]
Source: "..\target\release\clippa.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Clippa"; Filename: "{app}\clippa.exe"
Name: "{autodesktop}\Clippa"; Filename: "{app}\clippa.exe"; Tasks: desktopicon

[Registry]
; The same value the in-app "Start with Windows" switch uses.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Clippa"; ValueData: """{app}\clippa.exe"" --background"; Tasks: autostart

[Run]
Filename: "{app}\clippa.exe"; Description: "Start Clippa"; Flags: nowait postinstall skipifsilent

[Code]
{ Asks a running copy to quit, as its own tray menu would. Nothing is ever terminated. }
procedure QuitRunning;
var
  Code: Integer;
begin
  if FileExists(ExpandConstant('{app}\clippa.exe')) then
    if Exec(ExpandConstant('{app}\clippa.exe'), '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code) then
      Sleep(700);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  QuitRunning;
  Result := '';
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  Value: String;
begin
  if Step = usUninstall then begin
    QuitRunning;
    { Also covers autostart that was switched on later, in the settings. }
    if RegQueryStringValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'Clippa', Value) then
      if Pos(Lowercase(ExpandConstant('{app}\clippa.exe')), Lowercase(Value)) > 0 then
        RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'Clippa');
  end;
end;
