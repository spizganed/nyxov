; Revry for Windows: a per-user installer (Inno Setup 6). Needs no administrator rights.
; Compile on Windows:
;   iscc /DAppVersion=0.1.0 /DStageDir=dist\windows /DOutDir=dist packaging\windows\revry.iss
; Output: Revry-<version>-windows-x64-setup.exe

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
AppName=Revry
AppVersion={#AppVersion}
AppPublisher=spizganed
AppPublisherURL=https://github.com/spizganed/revry
AppSupportURL=https://github.com/spizganed/revry/issues
AppUpdatesURL=https://github.com/spizganed/revry/releases/latest
DefaultDirName={localappdata}\Programs\Revry
DisableDirPage=yes
DefaultGroupName=Revry
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir={#OutDir}
OutputBaseFilename=Revry-{#AppVersion}-windows-x64-setup
SetupIconFile=..\..\assets\icons\revry.ico
UninstallDisplayIcon={app}\revry-ui.exe
UninstallDisplayName=Revry
LicenseFile=..\..\LICENSE
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=force
RestartApplications=no

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#StageDir}\revry-ui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\revry-daemon.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\revry.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\*.dll"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Revry"; Filename: "{app}\revry-ui.exe"; IconFilename: "{app}\revry-ui.exe"
Name: "{autodesktop}\Revry"; Filename: "{app}\revry-ui.exe"; IconFilename: "{app}\revry-ui.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\revry-ui.exe"; Description: "{cm:LaunchProgram,Revry}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Remove Start-with-Windows registry key if enabled in Settings.
Filename: "{sys}\reg.exe"; Parameters: "delete HKCU\Software\Microsoft\Windows\CurrentVersion\Run /v Revry /f"; Flags: runhidden; RunOnceId: "RevryAutostart"

[CustomMessages]
en.DeleteSettings=Delete your Revry settings and cache too?%n%nYour saved clips in Videos\Revry are kept. Select No to keep settings for a later install.

[Code]
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if (CurUninstallStep = usPostUninstall) and not UninstallSilent then
    if SuppressibleMsgBox(CustomMessage('DeleteSettings'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES then
    begin
      DelTree(ExpandConstant('{userappdata}\revry'), True, True, True);
      DelTree(ExpandConstant('{localappdata}\revry'), True, True, True);
    end;
end;
