; Inno Setup script for the per-user Windows installer (FR-7.1).
;
; Build the bundled binaries into `dist\` first (scripts\bundle-dlls.ps1 or
; scripts\package-windows.ps1), then compile this file with Inno Setup 6:
;   iscc /DAppVersion=<version> packaging\windows\lwengine.iss
;
; The installer needs no UAC elevation: it installs under the current user's
; LocalAppData and only writes HKCU for the optional autostart entry.

#ifndef AppVersion
#define AppVersion "0.1.0"
#endif

[Setup]
AppId={{7C3B2B14-5C3F-4F53-9E5A-2F4C5E6D8A10}
AppName=LWEngine
AppVersion={#AppVersion}
AppPublisher=LWEngine
DefaultDirName={localappdata}\Programs\LWEngine
DefaultGroupName=LWEngine
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\..\target\package
OutputBaseFilename=LWEngine-{#AppVersion}-windows-x64-setup
Compression=lzma2/max
SolidCompression=yes
SetupIconFile=..\..\assets\lwengine.ico
UninstallDisplayIcon={app}\lwe-gui.exe
WizardStyle=modern

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "autostart"; Description: "Start LWEngine when I sign in"; GroupDescription: "Startup:"; Flags: checkedonce
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Additional shortcuts:"; Flags: unchecked

[Files]
Source: "..\..\dist\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "..\..\CHANGELOG.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\LWEngine"; Filename: "{app}\lwe-gui.exe"; IconFilename: "{app}\lwengine.ico"
Name: "{userdesktop}\LWEngine"; Filename: "{app}\lwe-gui.exe"; IconFilename: "{app}\lwengine.ico"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "LWEngine"; ValueData: """{app}\lwe-gui.exe"" --minimized"; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\lwe-gui.exe"; Description: "Start LWEngine now"; Flags: nowait postinstall skipifsilent
