; img-ab installer (Inno Setup 6). Per user, no admin rights needed.
; Build: ISCC.exe /DAppVersion=0.1.0 installer\img-ab.iss
; (paths are relative to this file; the version defaults to 0.0.0)
;
; It also moves people off the old Electron img-ab (0.0.17 and earlier), which
; Squirrel installed in %LOCALAPPDATA%\img_ab and which can't update itself:
; that copy is closed and uninstalled, and its Send To and desktop shortcuts are
; replaced with ones for this version.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef AppName
  #define AppName "img-ab"
#endif
#ifndef AppId
  #define AppId "{{3F6C2A9E-7B41-4D8A-9E53-1C2B7D4A6F80}"
#endif
; Where Squirrel put the old Electron app.
#ifndef OldAppDir
  #define OldAppDir "{localappdata}\img_ab"
#endif
#ifndef OldUninstallKey
  #define OldUninstallKey "img_ab"
#endif
#define AppExe "img-ab.exe"
#define AppUrl "https://github.com/the-database/img-ab"

[Setup]
AppId={#AppId}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=the-database
AppPublisherURL={#AppUrl}
AppSupportURL={#AppUrl}
AppUpdatesURL={#AppUrl}/releases
VersionInfoVersion={#AppVersion}
DefaultDirName={autopf}\{#AppName}
DisableDirPage=auto
DisableProgramGroupPage=yes
DisableReadyPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=Output
OutputBaseFilename=img-ab-setup-x64
SetupIconFile=..\assets\logo.ico
UninstallDisplayIcon={app}\{#AppExe}
WizardStyle=modern
Compression=lzma2
SolidCompression=yes
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "sendto"; Description: "Add img-ab to the &Send To menu (select images or folders, right-click, Send to > img-ab)"
; Hidden when the old app had a desktop shortcut: that one is replaced anyway.
Name: "desktopicon"; Description: "Create a &desktop shortcut"; Flags: unchecked; Check: not HadOldDesktop

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{usersendto}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: sendto
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Check: WantDesktopIcon

[Run]
Filename: "{app}\{#AppExe}"; Description: "Start img-ab"; Flags: nowait postinstall skipifsilent

; The updater writes this next to the exe while downloading.
[UninstallDelete]
Type: files; Name: "{app}\.img-ab-update.tmp"

[Code]
var
  HadOldDesktopShortcut: Boolean;

function OldDir: String;
begin
  Result := ExpandConstant('{#OldAppDir}');
end;

function OldAppInstalled: Boolean;
begin
  Result := FileExists(OldDir + '\Update.exe');
end;

{ True when the shortcut at Path starts something in the old app's folder. }
function PointsToOldApp(const Path: String): Boolean;
var
  Shell, Link: Variant;
  Target: String;
begin
  Result := False;
  if not FileExists(Path) then
    Exit;
  try
    Shell := CreateOleObject('WScript.Shell');
    Link := Shell.CreateShortcut(Path);
    Target := Link.TargetPath;
    Result := Pos(Lowercase(OldDir + '\'), Lowercase(Target)) = 1;
  except
    Log('Could not read shortcut ' + Path);
  end;
end;

procedure DeleteOldShortcut(const Path: String);
begin
  if PointsToOldApp(Path) then
  begin
    Log('Removing old shortcut ' + Path);
    DeleteFile(Path);
  end;
end;

function InitializeSetup: Boolean;
begin
  { Looked at before anything is removed: someone who had the old app on the
    desktop gets the new one there too. }
  HadOldDesktopShortcut := PointsToOldApp(ExpandConstant('{userdesktop}\img-ab.lnk'));
  Result := True;
end;

function HadOldDesktop: Boolean;
begin
  Result := HadOldDesktopShortcut;
end;

function WantDesktopIcon: Boolean;
begin
  Result := HadOldDesktopShortcut or WizardIsTaskSelected('desktopicon');
end;

procedure RemoveOldApp;
var
  Code: Integer;
  Cmd: String;
begin
  Log('Removing the old img-ab from ' + OldDir);
  { Close the old app if it is open; only processes started from its folder. }
  Cmd := '-NoProfile -NonInteractive -Command "Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith(''' +
    OldDir + '\'', [StringComparison]::OrdinalIgnoreCase) } | Stop-Process -Force"';
  Exec('powershell.exe', Cmd, '', SW_HIDE, ewWaitUntilTerminated, Code);
  { Squirrel's own uninstall: removes the app, its shortcuts and its entry in
    Installed apps. -s keeps it quiet. }
  if not Exec(OldDir + '\Update.exe', '--uninstall -s', OldDir, SW_HIDE, ewWaitUntilTerminated, Code) then
    Log('Could not start the old uninstaller');
  Log('Old uninstaller exit code ' + IntToStr(Code));
  { Whatever it left behind. }
  DeleteOldShortcut(ExpandConstant('{userprograms}\the-database\img-ab.lnk'));
  RemoveDir(ExpandConstant('{userprograms}\the-database'));
  DeleteOldShortcut(ExpandConstant('{userdesktop}\img-ab.lnk'));
  DeleteOldShortcut(ExpandConstant('{usersendto}\img-ab.lnk'));
  if DirExists(OldDir) then
    DelTree(OldDir, True, True, True);
  RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{#OldUninstallKey}');
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  { Before the new files and shortcuts go in, so the old shortcuts of the same
    name are gone first. }
  if (CurStep = ssInstall) and OldAppInstalled then
    RemoveOldApp;
end;
