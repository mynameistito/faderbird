#ifndef Version
  #error Version must come from Cargo.toml
#endif
[Setup]
AppId={{21C53983-176E-47E0-BCF7-AD463E2CC011}
AppName=VoxArc
AppVersion={#Version}
AppPublisher=My Name is Tito
AppPublisherURL=https://github.com/mynameistito/voxarc
DefaultDirName={localappdata}\Programs\VoxArc
DisableDirPage=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
WizardStyle=modern
SetupIconFile=..\assets\voxarc.ico
UninstallDisplayIcon={app}\VoxArc.exe
OutputDir=..\dist
OutputBaseFilename=VoxArc-{#Version}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
CloseApplications=no
RestartApplications=no
VersionInfoVersion={#Version}.0
[Files]
Source: "..\target\release\voxarc.exe"; DestDir: "{app}"; DestName: "VoxArc.exe"; Flags: ignoreversion
Source: "..\target\release\voxarcctl.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD_PARTY.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\voxarc.png"; DestDir: "{app}\assets"; Flags: ignoreversion
[Icons]
Name: "{userprograms}\VoxArc"; Filename: "{app}\VoxArc.exe"; WorkingDir: "{app}"
[Run]
Filename: "{app}\VoxArc.exe"; Parameters: "--setup"; Description: "Launch VoxArc"; Flags: postinstall nowait skipifsilent
