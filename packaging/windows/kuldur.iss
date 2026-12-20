#ifndef MyVersion
  #define MyVersion "0.1.0"
#endif
#ifndef SourceRoot
  #define SourceRoot "..\.."
#endif

[Setup]
AppId={{61F88085-50C8-42B9-89AF-840C946127A9}
AppName=Kuldur
AppVersion={#MyVersion}
AppPublisher=Kuldur
DefaultDirName={localappdata}\Programs\Kuldur
DefaultGroupName=Kuldur
PrivilegesRequired=lowest
OutputBaseFilename=Kuldur-{#MyVersion}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
UninstallDisplayIcon={app}\kuldur.exe

[Files]
Source: "{#SourceRoot}\target\release\kuldur.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceRoot}\whisper-bundle\whisper-cli.exe"; DestDir: "{app}\tools\whisper"; Flags: ignoreversion
Source: "{#SourceRoot}\config\config.example.yaml"; DestDir: "{app}\config"; Flags: ignoreversion onlyifdoesntexist
Source: "{#SourceRoot}\brain\README.md"; DestDir: "{app}\brain"; Flags: ignoreversion onlyifdoesntexist
Source: "{#SourceRoot}\skills\README.md"; DestDir: "{app}\skills"; Flags: ignoreversion onlyifdoesntexist

[Dirs]
Name: "{app}\workspace"
Name: "{app}\brain\vault"
Name: "{app}\data"
Name: "{app}\tools\whisper"

[Icons]
Name: "{group}\Kuldur"; Filename: "{app}\kuldur.exe"; Parameters: "--serve --open"; WorkingDir: "{app}"
Name: "{userdesktop}\Kuldur"; Filename: "{app}\kuldur.exe"; Parameters: "--serve --open"; WorkingDir: "{app}"; Tasks: desktopicon

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Additional icons:"; Flags: unchecked

[Run]
Filename: "{app}\kuldur.exe"; Parameters: "--serve --open"; Description: "Launch Kuldur (open Settings, then Setup, to download the models)"; Flags: nowait postinstall skipifsilent
