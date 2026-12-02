#ifndef AppVersion
  #define AppVersion "1.0.0"
#endif

[Setup]
AppId={{8F9F1A73-5D3C-4CC4-9A2D-2C9F0AF12D4B}
AppName=Kikai FinTech
AppVersion={#AppVersion}
AppPublisher=Kikai FinTech
DefaultDirName={autopf}\Kikai FinTech
DefaultGroupName=Kikai FinTech
UninstallDisplayIcon={app}\kikaifintech.exe
OutputDir=..\dist
OutputBaseFilename=KikaiFinTech-Setup-{#AppVersion}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
PrivilegesRequired=lowest

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Additional shortcuts:"

[Files]
Source: "..\target\release\kikaifintech.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Kikai FinTech"; Filename: "{app}\kikaifintech.exe"
Name: "{autodesktop}\Kikai FinTech"; Filename: "{app}\kikaifintech.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\kikaifintech.exe"; Description: "Launch Kikai FinTech"; Flags: postinstall nowait skipifsilent
