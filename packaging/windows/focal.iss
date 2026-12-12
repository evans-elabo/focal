; The Windows installer: Focal-Setup.exe, made by scripts/release-windows.ps1
; with Inno Setup 6. Per-user, no administrator rights: Focal goes in
; %LOCALAPPDATA%\Programs\Focal, with a Start menu shortcut, the focal
; command on the user's PATH, and an uninstaller in Installed apps that
; removes all of it (docs/windows-port-findings.md §8, ADR-025).
;
; The settings (%APPDATA%\Focal) and the log (%LOCALAPPDATA%\Focal) are the
; user's and stay when Focal is uninstalled.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
; Where the built programs are: focal.exe, focal-cli.exe and focal-guard.exe.
#ifndef Built
  #define Built "..\..\target\release"
#endif
; WinSparkle.dll and its licence (the updater, ADR-036), from
; release-windows.ps1. Without it Focal still runs, without updates.
#ifndef WinSparkle
  #define WinSparkle "..\..\target\winsparkle\0.9.4"
#endif

[Setup]
; Never change: Windows knows an installed Focal by it.
AppId={{A5F2382F-9A93-4B77-AB18-2BE5D2C68AC2}
AppName=Focal
AppVersion={#AppVersion}
AppVerName=Focal {#AppVersion}
AppPublisher=Evans Elabo
AppPublisherURL=https://github.com/ellaboevans/focal
AppSupportURL=https://github.com/ellaboevans/focal/issues
AppUpdatesURL=https://github.com/ellaboevans/focal/releases
PrivilegesRequired=lowest
DefaultDirName={autopf}\Focal
DisableProgramGroupPage=yes
DisableReadyPage=yes
; Windows 11 22H2 or later, 64-bit.
MinVersion=10.0.22621
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; The focal command goes on the PATH; tell running programs.
ChangesEnvironment=yes
; Focal is quit by [Code] below, not by the Restart Manager.
CloseApplications=no
SetupIconFile=..\..\assets\focal.ico
UninstallDisplayIcon={app}\focal.exe
UninstallDisplayName=Focal
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
OutputDir=..\..\dist
OutputBaseFilename=Focal-Setup
VersionInfoVersion={#AppVersion}
VersionInfoProductName=Focal

[Files]
Source: "{#Built}\focal.exe"; DestDir: "{app}"; Flags: ignoreversion
; Locks the PC if Focal is ended during a guest lock (ADR-038).
Source: "{#Built}\focal-guard.exe"; DestDir: "{app}"; Flags: ignoreversion
; The command line: a console program named focal.com, so "focal status"
; in a terminal runs it (.com comes before .exe) and prints its answer.
Source: "{#Built}\focal-cli.exe"; DestDir: "{app}"; DestName: "focal.com"; Flags: ignoreversion
Source: "{#WinSparkle}\WinSparkle.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#WinSparkle}\COPYING.txt"; DestDir: "{app}"; DestName: "WinSparkle-LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Focal"; Filename: "{app}\focal.exe"

[Registry]
; focal:// links work before Focal first starts (Focal writes the same at
; every start).
Root: HKCU; Subkey: "Software\Classes\focal"; ValueType: string; ValueName: ""; ValueData: "URL:Focal"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\focal"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\focal\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\focal.exe"" ""%1"""
; Launch at login is Focal's own setting; uninstalling turns it off.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "Focal"; Flags: uninsdeletevalue dontcreatekey

[Run]
Filename: "{app}\focal.exe"; Description: "Start Focal"; Flags: nowait postinstall skipifsilent
; A silent install (winget, an update) has no "Start Focal" box: start it
; again only if it was running, so an update doesn't leave it stopped.
Filename: "{app}\focal.exe"; Flags: nowait; Check: RestartAfterSilentInstall

[Code]
const
  EnvKey = 'Environment';

var
  WasRunning: Boolean;

function FocalRunning: Boolean;
begin
  Result := (FindWindowByClassName('FocalMain') <> 0) or (FindWindowByWindowName('Focal Settings') <> 0);
end;

function RestartAfterSilentInstall: Boolean;
begin
  Result := WizardSilent and WasRunning;
end;

{ Quit a running Focal (and its settings window), so its files can be
  replaced or removed: ask it to quit, give it a moment, then end what's left. }
procedure StopFocal;
var
  Cli: string;
  Code, I: Integer;
begin
  if FocalRunning then
    WasRunning := True;
  Cli := ExpandConstant('{app}\focal.com');
  if FileExists(Cli) then
    Exec(Cli, 'quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  for I := 1 to 20 do
  begin
    if not FocalRunning then
      Break;
    Sleep(150);
  end;
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM focal.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

function InPath(Paths, Dir: string): Integer;
begin
  Result := Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(Paths) + ';');
end;

procedure AddToPath;
var
  Paths, Dir: string;
begin
  Dir := ExpandConstant('{app}');
  if not RegQueryStringValue(HKCU, EnvKey, 'Path', Paths) then
    Paths := '';
  if InPath(Paths, Dir) > 0 then
    Exit;
  if (Paths <> '') and (Paths[Length(Paths)] <> ';') then
    Paths := Paths + ';';
  RegWriteExpandStringValue(HKCU, EnvKey, 'Path', Paths + Dir);
end;

procedure RemoveFromPath;
var
  Paths, Dir, S: string;
  P: Integer;
begin
  Dir := ExpandConstant('{app}');
  if not RegQueryStringValue(HKCU, EnvKey, 'Path', Paths) then
    Exit;
  P := InPath(Paths, Dir);
  if P = 0 then
    Exit;
  { Remove ";Dir" from ";Paths;", then the outer semicolons. }
  S := ';' + Paths + ';';
  Delete(S, P, Length(Dir) + 1);
  RegWriteExpandStringValue(HKCU, EnvKey, 'Path', Copy(S, 2, Length(S) - 2));
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopFocal;
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    AddToPath;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    StopFocal;
    RemoveFromPath;
  end;
end;
