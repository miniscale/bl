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

[Code]
// 只清理由本次安装路径注册的启动项及运行时通知快捷方式。
// LOCALAPPDATA 下的账号、配置、数据库和备份不会被卸载器删除。
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  RunValue, ExePath, LinkPath: String;
  Shell, Link: Variant;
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
