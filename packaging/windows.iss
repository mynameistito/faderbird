#ifndef Version
  #error Version must come from Cargo.toml
#endif
#define DesktopMutex "VoxArcDesktop-21C53983-176E-47E0-BCF7-AD463E2CC011"
#define RunKey "Software\Microsoft\Windows\CurrentVersion\Run"
#define RunValue "Faderbird"
#define DesktopHash GetSHA256OfFile(AddBackslash(SourcePath) + "..\target\release\faderbird.exe")
#define CliHash GetSHA256OfFile(AddBackslash(SourcePath) + "..\target\release\faderbird-cli.exe")
[Setup]
AppId={{21C53983-176E-47E0-BCF7-AD463E2CC011}
AppName=Faderbird
AppVersion={#Version}
AppPublisher=My Name is Tito
AppPublisherURL=https://github.com/mynameistito/faderbird
DefaultDirName={localappdata}\Programs\Faderbird
UsePreviousAppDir=yes
DisableDirPage=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
WizardStyle=modern
SetupIconFile=..\assets\brand\faderbird.ico
UninstallDisplayIcon={app}\Faderbird.exe
OutputDir=..\dist
OutputBaseFilename=Faderbird-{#Version}-windows-x64-setup
#if GetEnv("GITHUB_EVENT_NAME") == "pull_request"
Compression=lzma2/fast
#else
Compression=lzma2
#endif
SolidCompression=yes
; Leave background stdio clients connected during a desktop upgrade.
CloseApplications=no
AppMutex={#DesktopMutex}
SetupMutex=VoxArcSetup-21C53983-176E-47E0-BCF7-AD463E2CC011
RestartApplications=no
VersionInfoVersion={#Version}.0
[Files]
Source: "..\target\release\faderbird.exe"; DestDir: "{app}"; DestName: "Faderbird.exe"; Flags: ignoreversion
Source: "..\target\release\faderbird-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD_PARTY.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\brand\faderbird.png"; DestDir: "{app}\assets\brand"; Flags: ignoreversion
Source: "..\assets\brand\faderbird.svg"; DestDir: "{app}\assets\brand"; Flags: ignoreversion
[Icons]
Name: "{userprograms}\Faderbird"; Filename: "{app}\Faderbird.exe"; WorkingDir: "{app}"
[Run]
Filename: "{app}\Faderbird.exe"; Parameters: "--setup"; Description: "Launch Faderbird"; Flags: postinstall nowait skipifsilent; Check: Verified
Filename: "{app}\Faderbird.exe"; Parameters: "--updated"; Flags: nowait; Check: FromDesktop and Verified

[Code]
const
  NativeHkcu = $80000001;
  ReadRegSz = $02 or $10000000; // RRF_RT_REG_SZ or RRF_NOEXPAND

var
  OldDesktop, OldCli, OldLegacyCli: String;
  Installed: Boolean;

function ReplaceImage(const Source, Dest: String; Flags: Cardinal): Boolean;
  external 'MoveFileExW@kernel32.dll stdcall';

function ReadRegistryValue(Root: Cardinal; const Key, Name: String; Flags: Cardinal;
  ValueType: Cardinal; Buffer: String; var Size: Cardinal): Integer;
  external 'RegGetValueW@advapi32.dll stdcall uninstallonly';

function Verified: Boolean;
begin
  // Silent Run entries can be evaluated before ssPostInstall.
  try
    Result :=
      (CompareText(GetSHA256OfFile(ExpandConstant('{app}\Faderbird.exe')), '{#DesktopHash}') = 0) and
      (CompareText(GetSHA256OfFile(ExpandConstant('{app}\faderbird-cli.exe')), '{#CliHash}') = 0);
  except
    Log(GetExceptionMessage);
    Result := False;
  end;
end;

function FromDesktop: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:FADERBIRDUPDATE|0}') = '1');
end;

function InitializeSetup: Boolean;
var
  Attempt: Integer;
begin
  Result := True;
  if FromDesktop then
    for Attempt := 1 to 150 do begin
      if not CheckForMutexes('{#DesktopMutex}') then exit;
      Sleep(100);
    end;
  // AppMutex still prevents replacing files if shutdown timed out.
end;

// Old proxies can outlive an upgrade. Only reclaim a backup if its
// contents still match the checksum recorded in its name.
procedure CleanBackups(const Path: String);
var
  Found: TFindRec;
  Prefix, Candidate, Hash: String;
begin
  Prefix := ExtractFileName(Path) + '.faderbird-old-';
  if FindFirst(ExtractFilePath(Path) + Prefix + '*', Found) then
  try
    repeat
      Candidate := ExtractFilePath(Path) + Found.Name;
      Hash := Copy(Found.Name, Length(Prefix) + 1, 64);
      if (Length(Hash) = 64) and (Copy(Found.Name, Length(Prefix) + 65, 1) = '-') and
          FileExists(Candidate) then
        try
          if Hash = GetSHA256OfFile(Candidate) then DeleteFile(Candidate);
        except
          Log('Leaving an inaccessible previous version in place.');
        end;
    until not FindNext(Found);
  finally
    FindClose(Found);
  end;
end;

// The GUI holds the app mutex. A running stdio client can still own the
// executable image after the GUI has stopped. Rename it without killing it.
procedure Stage(const Name: String; var Backup: String);
var
  Path, Candidate, Prefix: String;
  Slot: Integer;
begin
  Path := ExpandConstant('{app}\') + Name;
  if not FileExists(Path) then exit;
  Prefix := Path + '.faderbird-old-' + GetSHA256OfFile(Path) + '-';
  for Slot := 0 to 15 do begin
    Candidate := Prefix + IntToStr(Slot);
    if not FileExists(Candidate) and RenameFile(Path, Candidate) then begin
      Backup := Candidate;
      exit;
    end;
  end;
  RaiseException('Close Faderbird and its CLI sessions, then retry the upgrade.');
end;

procedure Finish(const Name, Backup: String);
var
  Path: String;
begin
  if Backup = '' then exit;
  Path := ExpandConstant('{app}\') + Name;
  if Installed then begin
    if not DeleteFile(Backup) then
      Log('A running client still uses the previous version. Cleanup will retry at the next upgrade.');
  end else if FileExists(Backup) and not ReplaceImage(Backup, Path, 1) then
    SuppressibleMsgBox('Could not restore ' + Name + '. The previous copy is at ' +
      Backup + '.', mbError, MB_OK, IDOK);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssInstall then begin
    try
      Stage('Faderbird.exe', OldDesktop);
      Stage('faderbird-cli.exe', OldCli);
      Stage('voxarcctl.exe', OldLegacyCli);
    except
      SuppressibleMsgBox(GetExceptionMessage, mbError, MB_OK, IDOK);
      Abort;
    end;
  end else if CurStep = ssPostInstall then begin
    // The wizard can reach this point after an ignored copy error.
    // Never launch a partial installation or discard a usable previous image.
    Installed := Verified;
    if not Installed then
      SuppressibleMsgBox('Faderbird setup could not verify both programs. ' +
          'Close setup to restore any previous version, then try again.',
          mbError, MB_OK, IDOK);
  end;
end;

function GetCustomSetupExitCode: Integer;
begin
  if Installed then Result := 0 else Result := 12;
end;

procedure DeinitializeSetup;
begin
  Finish('Faderbird.exe', OldDesktop);
  Finish('faderbird-cli.exe', OldCli);
  Finish('voxarcctl.exe', OldLegacyCli);
  // A previous rollback might have been unable to restore a locked path.
  // Keep those copies through every failed attempt.
  if Installed then begin
    CleanBackups(ExpandConstant('{app}\Faderbird.exe'));
    CleanBackups(ExpandConstant('{app}\faderbird-cli.exe'));
    CleanBackups(ExpandConstant('{app}\voxarcctl.exe'));
  end;
end;

function OpenInstalledFile(const Path: String; Access, Share, Security,
  Disposition, Flags, Template: Cardinal): THandle;
  external 'CreateFileW@kernel32.dll stdcall uninstallonly';
function FinalFilePath(FileHandle: THandle; Buffer: String; Capacity, Flags: Cardinal): Cardinal;
  external 'GetFinalPathNameByHandleW@kernel32.dll stdcall uninstallonly';
function CloseInstalledFile(FileHandle: THandle): Boolean;
  external 'CloseHandle@kernel32.dll stdcall uninstallonly';

// Match Rust canonicalize, including installs under a junction or short path.
// Only open installation paths, never a path taken from the Run key.
function ResolvedPath(const Path: String): String;
var
  Image: THandle;
  Count: Cardinal;
begin
  Result := '';
  // FILE_FLAG_BACKUP_SEMANTICS also permits opening a directory.
  Image := OpenInstalledFile(Path, 0, 7, 0, 3, $02000000, 0);
  if Image = THandle(-1) then exit;
  try
    SetLength(Result, 32768);
    Count := FinalFilePath(Image, Result, Length(Result), 0);
    if (Count = 0) or (Count >= Length(Result)) then begin
      Result := '';
      exit;
    end;
    SetLength(Result, Count);
    if Copy(Result, 1, 8) = '\\?\UNC\' then
      Result := '\\' + Copy(Result, 9, Length(Result))
    else if (Copy(Result, 1, 4) = '\\?\') and (Copy(Result, 6, 1) = ':') then
      Delete(Result, 1, 4);
  finally
    CloseInstalledFile(Image);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Command, Expected: String;
  Size: Cardinal;
begin
  if CurUninstallStep <> usUninstall then exit;
  Expected := ResolvedPath(ExpandConstant('{app}\Faderbird.exe'));
  if Expected = '' then begin
    // The user may have removed the executable before running uninstall.
    Expected := ResolvedPath(ExpandConstant('{app}'));
    if Expected = '' then Expected := ExpandConstant('{app}');
    Expected := AddBackslash(Expected) + 'Faderbird.exe';
  end;
  // Read only a plain string so an expandable command cannot match by accident.
  Expected := '"' + Expected + '" --login' + #0;
  SetLength(Command, Length(Expected));
  Size := Length(Expected) * 2;
  if (ReadRegistryValue(NativeHkcu, '{#RunKey}', '{#RunValue}', ReadRegSz, 0, Command, Size) = 0) and
      (Size = Length(Expected) * 2) and (CompareText(Command, Expected) = 0) then
    if not RegDeleteValue(HKCU, '{#RunKey}', '{#RunValue}') then
      Log('Could not remove the Faderbird sign-in entry.');
end;
