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
; The recorder goes last: Windows can start it at login while the setup
; copies, and it would hold the DLLs (see MoveAside).
Source: "{#StageDir}\*.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\nyxov.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\nyxov-ui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\nyxov-daemon.exe"; DestDir: "{app}"; Flags: ignoreversion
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
en.DeleteSettings=Delete your Nyxov settings too?%n%nYour saved clips are kept (you are asked about them next). Select No to keep settings for a later install.
en.DeleteClips=Also delete your clips?%n%nThis permanently deletes the folder and everything in it:%n%n%1%n%nSelect No to keep your clips.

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

var
  MovedAside: Boolean;

// Rename the old programs, which also works while they run. So nothing can
// start them again (Windows at login, a click) while the setup copies.
procedure MoveAside(const Name: String);
var
  Path: String;
begin
  Path := ExpandConstant('{app}\') + Name;
  if FileExists(Path) then
  begin
    DeleteFile(Path + '.old');
    RenameFile(Path, Path + '.old');
    MovedAside := True;
  end;
end;

// Delete a renamed program, or put it back when the setup did not finish.
procedure ClearAside(const Name: String);
var
  Path: String;
begin
  Path := ExpandConstant('{app}\') + Name;
  if FileExists(Path) then
    DeleteFile(Path + '.old')
  else
    RenameFile(Path + '.old', Path);
end;

procedure DeinitializeSetup;
begin
  if MovedAside then
  begin
    ClearAside('nyxov-daemon.exe');
    ClearAside('nyxov-ui.exe');
  end;
end;

procedure KillNyxov;
var
  ResultCode: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM nyxov-daemon.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM nyxov-ui.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

procedure StopNyxovProcesses(const Installing: Boolean);
var
  ResultCode: Integer;
  NyxovExe: String;
begin
  NyxovExe := ExpandConstant('{app}\nyxov.exe');
  if FileExists(NyxovExe) then
  begin
    { `nyxov quit` waits up to 90 s until the daemon is gone. A nyxov.exe
      older than rc.14 has no `quit`: give a clip save time to finish
      before the forced stop below. }
    if not Exec(NyxovExe, 'quit', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) or (ResultCode <> 0) then
      Sleep(1500);
  end;
  if Installing then
  begin
    MoveAside('nyxov-daemon.exe');
    MoveAside('nyxov-ui.exe');
  end;
  KillNyxov;
  Sleep(200);
end;

function ShouldRelaunchAfterUpdate: Boolean;
begin
  Result := ExpandConstant('{param:RELAUNCH|0}') = '1';
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopNyxovProcesses(True);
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

// Expand %VAR% parts of a registry path (REG_EXPAND_SZ is returned raw).
function ExpandPercentVars(const S: String): String;
var
  P, Q: Integer;
  Rest: String;
begin
  Result := '';
  Rest := S;
  repeat
    P := Pos('%', Rest);
    if P = 0 then
      Break;
    Result := Result + Copy(Rest, 1, P - 1);
    Rest := Copy(Rest, P + 1, Length(Rest));
    Q := Pos('%', Rest);
    if Q = 0 then
    begin
      Result := Result + '%';
      Break;
    end;
    Result := Result + GetEnv(Copy(Rest, 1, Q - 1));
    Rest := Copy(Rest, Q + 1, Length(Rest));
  until False;
  Result := Result + Rest;
end;

// The Videos known folder (follows a moved Videos folder), else %USERPROFILE%\Videos.
function VideosFolder: String;
var
  V: String;
begin
  V := '';
  if not RegQueryStringValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders',
      '{18989B1D-99B5-455B-841C-AB7C74E4DDFC}', V) or (Trim(V) = '') then
    if not RegQueryStringValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders',
        'My Video', V) then
      V := '';
  V := ExpandPercentVars(Trim(V));
  if V = '' then
    V := GetEnv('USERPROFILE') + '\Videos';
  Result := RemoveBackslashUnlessRoot(V);
end;

// The clips folder: save_dir from config.toml, else Videos\Nyxov.
function ClipsFolder: String;
var
  Lines: TArrayOfString;
  I, P: Integer;
  L, Val: String;
begin
  Result := '';
  if LoadStringsFromFile(ExpandConstant('{userappdata}\nyxov\config.toml'), Lines) then
    for I := 0 to GetArrayLength(Lines) - 1 do
    begin
      L := Trim(Lines[I]);
      // save_dir is a top-level key: stop at the first table.
      if (L <> '') and (L[1] = '[') then
        Break;
      P := Pos('=', L);
      if (P = 0) or (Trim(Copy(L, 1, P - 1)) <> 'save_dir') then
        Continue;
      Val := Trim(Copy(L, P + 1, Length(L)));
      if (Length(Val) >= 2) and ((Val[1] = '"') or (Val[1] = '''')) then
      begin
        P := Pos(Val[1], Copy(Val, 2, Length(Val)));
        if P > 0 then
          Result := Trim(Copy(Val, 2, P - 1));
        // Basic strings escape backslashes; literal strings do not.
        if Val[1] = '"' then
          StringChangeEx(Result, '\\', '\', True);
      end;
      Break;
    end;
  if Result = '' then
    Result := VideosFolder + '\Nyxov'
  else
  begin
    StringChangeEx(Result, '/', '\', True);
    if (Result = '~') or (Copy(Result, 1, 2) = '~\') then
      Result := GetEnv('USERPROFILE') + Copy(Result, 2, Length(Result));
  end;
  Result := RemoveBackslashUnlessRoot(Result);
end;

// True when Dir may be deleted as the clips folder: absolute, not a drive
// root, not the user profile or Videos, not a parent of either, and named Nyxov.
function SafeToDeleteClips(const Dir: String): Boolean;
var
  D, Prof, Vid: String;
begin
  D := Lowercase(Dir);
  Prof := Lowercase(RemoveBackslashUnlessRoot(GetEnv('USERPROFILE')));
  Vid := Lowercase(VideosFolder);
  Result := (Length(D) > 3) and (Copy(D, 2, 2) = ':\')
    and (Prof <> '') and (D <> Prof) and (D <> Vid)
    and (Pos(D + '\', Prof + '\') <> 1) and (Pos(D + '\', Vid + '\') <> 1)
    // Only a folder of its own: a save_dir like Documents is never offered.
    and (ExtractFileName(D) = 'nyxov');
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DeleteAll, DeleteClips: Boolean;
  Clips: String;
begin
  if CurUninstallStep = usUninstall then
    StopNyxovProcesses(False);

  if CurUninstallStep = usPostUninstall then
  begin
    RemoveFromUserPath(ExpandConstant('{app}'));
    RemoveDir(ExpandConstant('{app}'));
    // Ask first: Yes removes everything, No keeps the logs and crash data.
    DeleteAll := False;
    if not UninstallSilent then
      DeleteAll := SuppressibleMsgBox(CustomMessage('DeleteSettings'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES;
    // Then ask about the clips folder (read before the config goes away).
    DeleteClips := False;
    if not UninstallSilent then
    begin
      Clips := ClipsFolder;
      if SafeToDeleteClips(Clips) and DirExists(Clips) then
        DeleteClips := SuppressibleMsgBox(FmtMessage(CustomMessage('DeleteClips'), [Clips]), mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES;
    end;
    if DeleteClips then
      DelTree(Clips, True, True, True);
    if DeleteAll then
    begin
      DelTree(ExpandConstant('{localappdata}\nyxov'), True, True, True);
      DelTree(ExpandConstant('{userappdata}\nyxov'), True, True, True);
    end
    else
      ClearRuntimeCache(ExpandConstant('{localappdata}\nyxov'));
  end;
end;
