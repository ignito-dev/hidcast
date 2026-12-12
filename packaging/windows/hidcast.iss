; HIDCast installer for Windows (Inno Setup 6).
;
;   iscc /DAppVersion=0.1.0 /DSourceExe=..\..\target\release\hidcast.exe ^
;        /DOutputDir=..\..\dist packaging\windows\hidcast.iss
;
; Per-user install (no administrator rights needed): %LOCALAPPDATA%\Programs\HIDCast,
; a Start Menu shortcut, an optional desktop shortcut, and an uninstaller in
; Settings > Apps. "Open HIDCast at login" is a setting inside the app.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceExe
  #define SourceExe "..\..\target\release\hidcast.exe"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif

[Setup]
AppId={{6B0E7C1E-3F4B-4E39-9E55-5A1D3C7F2B10}
AppName=HIDCast
AppVersion={#AppVersion}
AppVerName=HIDCast {#AppVersion}
AppPublisher=HIDCast
AppPublisherURL=https://github.com/ignito-dev/hidcast
AppSupportURL=https://github.com/ignito-dev/hidcast/issues
DefaultDirName={autopf}\HIDCast
DefaultGroupName=HIDCast
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename=HIDCast-{#AppVersion}-windows-x64-setup
SetupIconFile=..\..\assets\icon\HIDCast.ico
UninstallDisplayIcon={app}\HIDCast.exe
UninstallDisplayName=HIDCast
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "HIDCast.exe"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\..\firmware\LICENSE-EXCEPTION"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\..\firmware\LICENSE-NORDIC"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist

[Icons]
Name: "{group}\HIDCast"; Filename: "{app}\HIDCast.exe"
Name: "{group}\Uninstall HIDCast"; Filename: "{uninstallexe}"
Name: "{autodesktop}\HIDCast"; Filename: "{app}\HIDCast.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\HIDCast.exe"; Description: "{cm:LaunchProgram,HIDCast}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Remove the "Open HIDCast at login" entry if the app set one.
Filename: "{cmd}"; Parameters: "/C reg delete HKCU\Software\Microsoft\Windows\CurrentVersion\Run /v HIDCast /f"; Flags: runhidden; RunOnceId: "RemoveRunKey"
