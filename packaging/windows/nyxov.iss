; Nyxov for Windows: a per-user installer (Inno Setup 6). Needs no administrator rights.
; Compile on Windows:
;   iscc /DAppVersion=0.2.0 /DStageDir=dist\windows /DOutDir=dist packaging\windows\nyxov.iss
; Output: Nyxov-<version>-windows-x64-setup.exe

#ifndef AppVersion
  #error Give the version with /DAppVersion=<version>
#endif
#ifndef StageDir
  #error Give the staged release folder with /DStageDir=<folder>
#endif
#ifndef OutDir
  #define OutDir "."
#endif

[Setup]
; Keep AppId stable across versions so upgrades replace in-place.
AppId={{8E4C7A91-3D2F-4B6E-9A15-7C8D2E5F4A01}
AppName=Nyxov
AppVersion={#AppVersion}
AppPublisher=spizganed
AppPublisherURL=https://github.com/spizganed/nyxov
AppSupportURL=https://github.com/spizganed/nyxov/issues
AppUpdatesURL=https://github.com/spizganed/nyxov/releases/latest
DefaultDirName={localappdata}\Programs\Nyxov
DisableDirPage=yes
DefaultGroupName=Nyxov
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir={#OutDir}
OutputBaseFilename=Nyxov-{#AppVersion}-windows-x64-setup
SetupIconFile=..\..\assets\icons\nyxov.ico
UninstallDisplayIcon={app}\nyxov-ui.exe
UninstallDisplayName=Nyxov
LicenseFile=..\..\LICENSE
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=force
RestartApplications=no
ChangesEnvironment=yes

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[InstallDelete]
; 0.1.0 was named Revry; the upgrade keeps the AppId and the folder.
Type: files; Name: "{app}\revry.exe"
Type: files; Name: "{app}\revry-daemon.exe"
Type: files; Name: "{app}\revry-ui.exe"
Type: files; Name: "{autoprograms}\Revry.lnk"
Type: files; Name: "{autodesktop}\Revry.lnk"

[Files]
Source: "{#StageDir}\nyxov-ui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\nyxov-daemon.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\nyxov.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\*.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\FFmpeg-LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\FFmpeg-SOURCE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{autoprograms}\Nyxov"; Filename: "{app}\nyxov-ui.exe"; IconFilename: "{app}\nyxov-ui.exe"
Name: "{autodesktop}\Nyxov"; Filename: "{app}\nyxov-ui.exe"; IconFilename: "{app}\nyxov-ui.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\nyxov-ui.exe"; Description: "{cm:LaunchProgram,Nyxov}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\nyxov-ui.exe"; Flags: nowait postinstall; Check: ShouldRelaunchAfterUpdate

[UninstallRun]
; Remove Start-with-Windows registry key if enabled in Settings.
Filename: "{sys}\reg.exe"; Parameters: "delete HKCU\Software\Microsoft\Windows\CurrentVersion\Run /v Nyxov /f"; Flags: runhidden; RunOnceId: "NyxovAutostart"

[CustomMessages]
en.DeleteSettings=Delete your Nyxov settings too?%n%nYour saved clips in Videos\Nyxov are kept. Select No to keep settings for a later install.

[Code]
function NormalizePathEntry(const S: String): String;
begin
  Result := Lowercase(RemoveBackslashUnlessRoot(Trim(S)));
end;

procedure AddToUserPath(const Dir: String);
var
  OldPath, Rest, Entry, Target: String;
  SepPos: Integer;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', OldPath) then
    OldPath := '';

  Target := NormalizePathEntry(Dir);
  Rest := OldPath;
  while Rest <> '' do
  begin
    SepPos := Pos(';', Rest);
    if SepPos > 0 then
    begin
      Entry := Copy(Rest, 1, SepPos - 1);
      Delete(Rest, 1, SepPos);
    end
    else
    begin
      Entry := Rest;
      Rest := '';
    end;
    if NormalizePathEntry(Entry) = Target then
      Exit;
  end;

  if OldPath = '' then
    OldPath := Dir
  else if Copy(OldPath, Length(OldPath), 1) = ';' then
    OldPath := OldPath + Dir
  else
    OldPath := OldPath + ';' + Dir;

  RegWriteExpandStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', OldPath);
end;

procedure RemoveFromUserPath(const Dir: String);
var
  OldPath, NewPath, Rest, Entry, Target: String;
  SepPos: Integer;
  Removed: Boolean;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', OldPath) then
    Exit;

  Target := NormalizePathEntry(Dir);
  Rest := OldPath;
  NewPath := '';
  Removed := False;
  while Rest <> '' do
  begin
    SepPos := Pos(';', Rest);
    if SepPos > 0 then
    begin
      Entry := Copy(Rest, 1, SepPos - 1);
      Delete(Rest, 1, SepPos);
    end
    else
    begin
      Entry := Rest;
      Rest := '';
    end;
    if NormalizePathEntry(Entry) = Target then
      Removed := True
    else if Trim(Entry) <> '' then
    begin
      if NewPath = '' then
        NewPath := Entry
      else
        NewPath := NewPath + ';' + Entry;
    end;
  end;

  if Removed then
    RegWriteExpandStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', NewPath);
end;

procedure StopNyxovProcesses;
var
  ResultCode: Integer;
  NyxovExe: String;
begin
  NyxovExe := ExpandConstant('{app}\nyxov.exe');
  if FileExists(NyxovExe) then
  begin
    { `nyxov quit` waits up to 10 s until the daemon is gone. A nyxov.exe
      older than rc.14 has no `quit`: give a clip save time to finish
      before the forced stop below. }
    if not Exec(NyxovExe, 'quit', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) or (ResultCode <> 0) then
      Sleep(1500);
  end;
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM nyxov-daemon.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM nyxov-ui.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(200);
end;

function ShouldRelaunchAfterUpdate: Boolean;
begin
  Result := ExpandConstant('{param:RELAUNCH|0}') = '1';
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopNyxovProcesses;
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    AddToUserPath(ExpandConstant('{app}'));
end;

// Delete the cache (thumbnails, daemon.sock, ...) in Dir. Keep the logs
// (*.log, *.log.old), crashes\ and last-crash.* for bug reports.
procedure ClearRuntimeCache(Dir: String);
var
  Rec: TFindRec;
  Name: String;
begin
  if FindFirst(Dir + '\*', Rec) then
  try
    repeat
      Name := Rec.Name;
      if (Name = '.') or (Name = '..') or (Name = 'crashes') then
        Continue;
      if (Rec.Attributes and FILE_ATTRIBUTE_DIRECTORY) <> 0 then
        DelTree(Dir + '\' + Name, True, True, True)
      else if (CompareText(ExtractFileExt(Name), '.log') <> 0)
          and (CompareText(Copy(Name, Length(Name) - 7, 8), '.log.old') <> 0)
          and (CompareText(Copy(Name, 1, 11), 'last-crash.') <> 0) then
        DeleteFile(Dir + '\' + Name);
    until not FindNext(Rec);
  finally
    FindClose(Rec);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DeleteAll: Boolean;
begin
  if CurUninstallStep = usUninstall then
    StopNyxovProcesses;

  if CurUninstallStep = usPostUninstall then
  begin
    RemoveFromUserPath(ExpandConstant('{app}'));
    RemoveDir(ExpandConstant('{app}'));
    // Ask first: Yes removes everything, No keeps the logs and crash data.
    DeleteAll := False;
    if not UninstallSilent then
      DeleteAll := SuppressibleMsgBox(CustomMessage('DeleteSettings'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES;
    if DeleteAll then
    begin
      DelTree(ExpandConstant('{localappdata}\nyxov'), True, True, True);
      DelTree(ExpandConstant('{userappdata}\nyxov'), True, True, True);
    end
    else
      ClearRuntimeCache(ExpandConstant('{localappdata}\nyxov'));
  end;
end;
