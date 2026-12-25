; 使用 packaging/package.ps1 传入版本及暂存目录。支持 Inno Setup 6.5+。
#ifndef AppVersion
  #error AppVersion must be provided by package.ps1
#endif
#ifndef SourceDir
  #error SourceDir must be provided by package.ps1
#endif
#ifndef OutputDir
  #error OutputDir must be provided by package.ps1
#endif
#define AppName "B站直播抽奖助手"
#define AppExe "bili-lottery-desktop.exe"

[Setup]
AppId={{57F93DF8-BFD9-45D4-A311-7513CECAFE90}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
VersionInfoVersion={#AppVersion}.0
DefaultDirName={localappdata}\Programs\BiliLotteryRust
DefaultGroupName={#AppName}
DisableDirPage=no
DisableProgramGroupPage=no
AllowNoIcons=yes
UsePreviousAppDir=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir={#OutputDir}
OutputBaseFilename=bili-lottery-desktop-{#AppVersion}-windows-x64-setup
SetupIconFile=..\app.ico
UninstallDisplayIcon={app}\{#AppExe}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
UninstallDisplayName={#AppName}
InfoBeforeFile=使用说明.txt

[Languages]
Name: "chinesesimp"; MessagesFile: "ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式"; GroupDescription: "附加选项："; Flags: unchecked

[Files]
Source: "{#SourceDir}\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\使用说明.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"; AppUserModelID: "BiliLotteryRust.Desktop"
Name: "{group}\卸载 {#AppName}"; Filename: "{uninstallexe}"
Name: "{userdesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"; Tasks: desktopicon; AppUserModelID: "BiliLotteryRust.Desktop"

[Run]
; 主程序要求管理员权限，沿用安装器的提升权限，避免 postinstall 默认降权导致错误 740。
Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: postinstall nowait skipifsilent runascurrentuser

[Code]
// 只清理由本次安装路径注册的启动项及运行时通知快捷方式。
// LOCALAPPDATA 下的账号、配置、数据库和备份不会被卸载器删除。
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  RunValue, ExePath, LinkPath, UserId, UserDomain, Description, ActionPath,
    ActionName, ActionArgs, WorkingDirectory: String;
  Shell, Link, Network, Service, Folder, Task, Definition, Action, Trigger: Variant;
  TaskOwned: Boolean;
begin
  if CurUninstallStep <> usUninstall then Exit;
  ExePath := ExpandConstant('{app}\{#AppExe}');
  if RegQueryStringValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run',
    '{#AppName}', RunValue) then
  begin
    if (CompareText(RunValue, '"' + ExePath + '"') = 0) or
       (CompareText(RunValue, ExePath) = 0) then
      RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', '{#AppName}');
  end;
  // Validate the exact action, current user, logon trigger and elevation before deleting.
  // The Task Scheduler API has no compare-and-swap delete; a narrow race remains after this check.
  TaskOwned := False;
  try
    Network := CreateOleObject('WScript.Network');
    UserId := Network.UserName;
    UserDomain := Network.UserDomain;
    if UserDomain <> '' then UserId := UserDomain + '\' + UserId;
    Service := CreateOleObject('Schedule.Service');
    Service.Connect();
    Folder := Service.GetFolder('\');
    Task := Folder.GetTask('BiliLotteryRust-AutoStart');
    Definition := Task.Definition;
    if (Definition.Actions.Count = 1) and (Definition.Triggers.Count = 1) then
    begin
      Action := Definition.Actions.Item(1);
      Trigger := Definition.Triggers.Item(1);
      ActionPath := Action.Path;
      ActionName := ExtractFileName(ActionPath);
      ActionArgs := Action.Arguments;
      WorkingDirectory := Action.WorkingDirectory;
      Description := Definition.RegistrationInfo.Description;
      TaskOwned := (CompareText(Definition.Principal.UserId, UserId) = 0) and
        (CompareText(Trigger.UserId, UserId) = 0) and
        (Definition.Principal.LogonType = 3) and
        (Definition.Principal.RunLevel = 1) and
        (IDispatchInvoke(Trigger, False, 'Type', ['']) = 9) and
        (ActionArgs = '') and
        (((CompareText(Description, 'BiliLotteryRust login task v2') = 0) and
          (CompareText(ActionName, '{#AppExe}') = 0)) or
         ((Description = '') and (CompareText(ActionPath, ExePath) = 0))) and
        ((WorkingDirectory = '') or (CompareText(WorkingDirectory, ExtractFileDir(ActionPath)) = 0));
    end;
    if TaskOwned then
    begin
      Folder.DeleteTask('BiliLotteryRust-AutoStart', 0);
      Log('Deleted verified BiliLotteryRust login task.');
    end
    else
      Log('Preserved scheduled task because ownership or definition validation failed.');
  except
    // A missing task is harmless. Any inspection/deletion error is fail-closed.
    Log('Preserved scheduled task because ownership could not be verified or task inspection failed.');
  end;
  LinkPath := ExpandConstant('{userprograms}\{#AppName}.lnk');
  if FileExists(LinkPath) then
  begin
    try
      Shell := CreateOleObject('WScript.Shell');
      Link := Shell.CreateShortcut(LinkPath);
      if CompareText(Link.TargetPath, ExePath) = 0 then DeleteFile(LinkPath);
    except
      Log('Could not inspect notification shortcut; it was preserved.');
    end;
  end;
end;
