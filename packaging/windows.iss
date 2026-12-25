#ifndef Version
  #error Version must come from the Faderbird Blood package
#endif
#define DesktopMutex "VoxArcDesktop-21C53983-176E-47E0-BCF7-AD463E2CC011"
#define DesktopHash GetSHA256OfFile(AddBackslash(SourcePath) + "..\target\release\faderbird.exe")
#define CliHash GetSHA256OfFile(AddBackslash(SourcePath) + "..\target\release\faderbird-cli.exe")
#define CleanupHash GetSHA256OfFile(AddBackslash(SourcePath) + "..\target\release\faderbird-uninstall.exe")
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
Source: "..\target\release\faderbird-installer-helper.exe"; Flags: dontcopy
Source: "..\target\release\faderbird.exe"; DestDir: "{app}"; DestName: "Faderbird.exe"; Flags: ignoreversion
Source: "..\target\release\faderbird-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\faderbird-uninstall.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\mixer.png"; DestDir: "{app}\assets"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD_PARTY.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\brand\faderbird.png"; DestDir: "{app}\assets\brand"; Flags: ignoreversion
Source: "..\assets\brand\faderbird.svg"; DestDir: "{app}\assets\brand"; Flags: ignoreversion
Source: "..\assets\brand\faderbird-mark.rgba"; DestDir: "{app}\assets\brand"; Flags: ignoreversion
Source: "..\assets\fonts\*.ttf"; DestDir: "{app}\assets\fonts"; Flags: ignoreversion
[Icons]
Name: "{userprograms}\Faderbird"; Filename: "{app}\Faderbird.exe"; WorkingDir: "{app}"
[Run]
Filename: "{app}\Faderbird.exe"; Parameters: "--setup"; Description: "Launch Faderbird"; Flags: postinstall nowait skipifsilent; Check: Verified
Filename: "{app}\Faderbird.exe"; Parameters: "--updated"; Flags: nowait; Check: FromDesktop and Verified

[Code]
var
  Installed: Boolean;
  BackupJournal: String;

function Verified: Boolean;
begin
  // Silent Run entries can be evaluated before ssPostInstall.
  try
    Result :=
      (CompareText(GetSHA256OfFile(ExpandConstant('{app}\Faderbird.exe')), '{#DesktopHash}') = 0) and
      (CompareText(GetSHA256OfFile(ExpandConstant('{app}\faderbird-cli.exe')), '{#CliHash}') = 0) and
      (CompareText(GetSHA256OfFile(ExpandConstant('{app}\faderbird-uninstall.exe')), '{#CleanupHash}') = 0);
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

procedure RunImageHelper(const Operation: String);
var
  Status, Index: Integer;
  Output: TExecOutput;
  Detail: String;
begin
  if not ExecAndCaptureOutput(ExpandConstant('{tmp}\faderbird-installer-helper.exe'),
      Operation + ' ' + AddQuotes(ExpandConstant('{app}')) + ' ' + AddQuotes(BackupJournal),
      ExpandConstant('{tmp}'), SW_HIDE, ewWaitUntilTerminated, Status, Output) then
    RaiseException('Could not start the Faderbird maintenance helper. ' + SysErrorMessage(Status));
  Detail := '';
  for Index := 0 to GetArrayLength(Output.StdErr) - 1 do begin
    Log(Output.StdErr[Index]);
    if Detail <> '' then Detail := Detail + #13#10;
    Detail := Detail + Output.StdErr[Index];
  end;
  if Status <> 0 then begin
    if Detail = '' then Detail := 'Faderbird maintenance failed with exit code ' + IntToStr(Status) + '.';
    RaiseException(Detail);
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssInstall then begin
    try
      ExtractTemporaryFile('faderbird-installer-helper.exe');
      BackupJournal := ExpandConstant('{tmp}\faderbird-backups.json');
      RunImageHelper('stage');
    except
      SuppressibleMsgBox(GetExceptionMessage, mbError, MB_OK, IDOK);
      Abort;
    end;
  end else if CurStep = ssPostInstall then begin
    // The wizard can reach this point after an ignored copy error.
    // Never launch a partial installation or discard a usable previous image.
    Installed := Verified;
    if not Installed then
      SuppressibleMsgBox('Faderbird setup could not verify the installed files. ' +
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
  if (BackupJournal = '') or not FileExists(BackupJournal) then exit;
  try
    if Installed then RunImageHelper('commit')
    else RunImageHelper('rollback');
  except
    Log(GetExceptionMessage);
    if not Installed then SuppressibleMsgBox(GetExceptionMessage, mbError, MB_OK, IDOK);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Helper: String;
  Status: Integer;
begin
  if CurUninstallStep <> usUninstall then exit;
  Helper := ExpandConstant('{app}\faderbird-uninstall.exe');
  try
    if CompareText(GetSHA256OfFile(Helper), '{#CleanupHash}') <> 0 then begin
      Log('Skipping sign-in cleanup because the installed helper changed.');
      exit;
    end;
    if not Exec(Helper, '--remove-sign-in', ExpandConstant('{app}'), SW_HIDE,
        ewWaitUntilTerminated, Status) or (Status <> 0) then
      Log('Could not remove the Faderbird sign-in entry.');
  except
    Log(GetExceptionMessage);
  end;
end;
