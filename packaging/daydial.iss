; DayDial Inno Setup 6 per-user installer script
; Built locally via scripts\package-release.ps1 (zero admin privileges required).

#ifndef MyAppVersion
  #define MyAppVersion "0.3.1"
#endif
#ifndef MyRepoRoot
  #define MyRepoRoot ".."
#endif
#ifndef MySourceExe
  #define MySourceExe MyRepoRoot + "\target\release\daydial.exe"
#endif
#ifndef MyOutputDir
  #define MyOutputDir MyRepoRoot + "\dist\v" + MyAppVersion
#endif

#define MyAppName "DayDial"
#define MyAppPublisher "Yanagi42"
#define MyAppURL "https://github.com/Yanagi42/daydial"
#define MyAppExeName "daydial.exe"

[Setup]
AppId={{B9D3A61E-5D4F-4E91-9A63-74C1B8E20F41}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
LicenseFile={#MyRepoRoot}\LICENSE
OutputDir={#MyOutputDir}
OutputBaseFilename=DayDial-Setup-{#MyAppVersion}-x64
SetupIconFile={#MyRepoRoot}\crates\daydial-app\assets\app.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
ShowLanguageDialog=auto
ChangesEnvironment=yes
CloseApplications=yes
CloseApplicationsFilter={#MyAppExeName}
VersionInfoVersion={#MyAppVersion}.0
VersionInfoCompany={#MyAppPublisher}
VersionInfoProductName={#MyAppName}
VersionInfoDescription=DayDial Installer

[Languages]
Name: "chinesesimplified"; MessagesFile: "compiler:Default.isl,{#MyRepoRoot}\packaging\ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
chinesesimplified.TaskAutostart=开机时静默启动 {#MyAppName} 到系统托盘
chinesesimplified.TaskAddPath=将 {#MyAppName} 添加到用户 PATH（可在终端直接运行 daydial 命令）
chinesesimplified.TaskDesktopIcon=创建桌面快捷方式
chinesesimplified.IconComment=Windows 原生屏幕时间与专注计时器
chinesesimplified.LaunchApp=启动 {#MyAppName}
chinesesimplified.UninstallKeepData=是否保留您的 {#MyAppName} 历史专注记录与规则配置？
chinesesimplified.UninstallKeepDataHint=点击「是」保留历史数据；点击「否」将永久删除该目录。
english.TaskAutostart=Start {#MyAppName} silently in the system tray at Windows login
english.TaskAddPath=Add {#MyAppName} to User PATH (enables `daydial` CLI in terminal)
english.TaskDesktopIcon=Create a desktop shortcut
english.IconComment=Native Windows Screen-Time & Focus Chronometer
english.LaunchApp=Launch {#MyAppName}
english.UninstallKeepData=Do you want to keep your {#MyAppName} screen-time history and rules in:
english.UninstallKeepDataHint=Click Yes to keep your data, or No to delete it permanently.

[Tasks]
Name: "autostart"; Description: "{cm:TaskAutostart}"
Name: "addpath"; Description: "{cm:TaskAddPath}"
Name: "desktopicon"; Description: "{cm:TaskDesktopIcon}"; Flags: unchecked

[Files]
Source: "{#MySourceExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MyRepoRoot}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MyRepoRoot}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MyRepoRoot}\README_EN.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MyRepoRoot}\CHANGELOG.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Comment: "{cm:IconComment}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon; Comment: "{cm:IconComment}"

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "DayDial"; ValueData: """{app}\{#MyAppExeName}"" --silent"; Tasks: autostart; Flags: uninsdeletevalue

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchApp}"; Flags: nowait postinstall skipifsilent

[Code]
const
  WM_CLOSE = $0010;
  ENV_KEY = 'Environment';

procedure CloseRunningDayDial();
var
  Wnd: HWND;
  ResultCode: Integer;
begin
  Wnd := FindWindowByClassName('DayDialPanelClass');
  if Wnd <> 0 then
    PostMessage(Wnd, WM_CLOSE, 0, 0);
  Wnd := FindWindowByClassName('DayDialCapsuleClass');
  if Wnd <> 0 then
    PostMessage(Wnd, WM_CLOSE, 0, 0);
  Sleep(400);
  if (FindWindowByClassName('DayDialCapsuleClass') <> 0) or
     (FindWindowByClassName('DayDialPanelClass') <> 0) then
  begin
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM daydial.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Sleep(250);
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  CloseRunningDayDial();
  Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  CloseRunningDayDial();
  Result := True;
end;

function NormalizePathToken(S: String): String;
begin
  Result := Trim(S);
  while (Length(Result) > 1) and ((Result[Length(Result)] = '\') or (Result[Length(Result)] = '/')) do
    Delete(Result, Length(Result), 1);
  Result := Lowercase(Result);
end;

procedure AddDirToUserPath(Dir: String);
var
  OrigPath, NormDir, Seg, Rest: String;
  P: Integer;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, ENV_KEY, 'Path', OrigPath) then
    OrigPath := '';
  NormDir := NormalizePathToken(Dir);
  Rest := OrigPath;
  while Rest <> '' do
  begin
    P := Pos(';', Rest);
    if P > 0 then
    begin
      Seg := Copy(Rest, 1, P - 1);
      Delete(Rest, 1, P);
    end
    else
    begin
      Seg := Rest;
      Rest := '';
    end;
    if NormalizePathToken(Seg) = NormDir then
      Exit;
  end;
  if (OrigPath <> '') and (OrigPath[Length(OrigPath)] <> ';') then
    OrigPath := OrigPath + ';';
  RegWriteExpandStringValue(HKEY_CURRENT_USER, ENV_KEY, 'Path', OrigPath + Dir);
end;

procedure RemoveDirFromUserPath(Dir: String);
var
  OrigPath, NewPath, NormDir, Seg, Rest: String;
  P: Integer;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, ENV_KEY, 'Path', OrigPath) then
    Exit;
  NormDir := NormalizePathToken(Dir);
  NewPath := '';
  Rest := OrigPath;
  while Rest <> '' do
  begin
    P := Pos(';', Rest);
    if P > 0 then
    begin
      Seg := Copy(Rest, 1, P - 1);
      Delete(Rest, 1, P);
    end
    else
    begin
      Seg := Rest;
      Rest := '';
    end;
    if (Trim(Seg) <> '') and (NormalizePathToken(Seg) <> NormDir) then
    begin
      if NewPath <> '' then
        NewPath := NewPath + ';';
      NewPath := NewPath + Trim(Seg);
    end;
  end;
  if NewPath <> OrigPath then
    RegWriteExpandStringValue(HKEY_CURRENT_USER, ENV_KEY, 'Path', NewPath);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('addpath') then
    AddDirToUserPath(ExpandConstant('{app}'));
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataDir: String;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    RemoveDirFromUserPath(ExpandConstant('{app}'));
    RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', 'DayDial');
    DataDir := ExpandConstant('{localappdata}\DayDial');
    if DirExists(DataDir) and (not UninstallSilent) then
    begin
      if MsgBox(ExpandConstant('{cm:UninstallKeepData}') + #13#10 + DataDir + #13#10#13#10 + ExpandConstant('{cm:UninstallKeepDataHint}'), mbConfirmation, MB_YESNO) = IDNO then
        DelTree(DataDir, True, True, True);
    end;
  end;
end;
