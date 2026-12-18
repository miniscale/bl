@echo off
setlocal
rem 只提取并验证目标程序内嵌的编号 1 清单，不运行或修改该程序。
if "%~1"=="" (
  echo Usage: verify-admin-manifest.cmd "path\to\bili-lottery-desktop.exe"
  exit /b 2
)
if not exist "%~1" (
  echo Executable not found: %~1
  exit /b 2
)
where mt.exe >nul 2>&1 || call "%~dp0msvc-env.cmd" || exit /b 2
set "MANIFEST_TOOL=mt.exe"
rem 随机临时文件接收提取内容；提取与校验失败均返回非零，由发布脚本阻止替换旧程序。
set "EXTRACTED=%TEMP%\bili-lottery-manifest-%RANDOM%-%RANDOM%.xml"
"%MANIFEST_TOOL%" -nologo "-inputresource:%~1;#1" "-out:%EXTRACTED%"
if errorlevel 1 exit /b 1
"%MANIFEST_TOOL%" -nologo -manifest "%EXTRACTED%" -validate_manifest
if errorlevel 1 exit /b 1
rem 清单语法合法仍可能缺少发布设置，另行检查权限和高分屏适配标记。
rem 检查失败时保留提取结果以便排查，全部通过后才清理临时文件。
rem 下列 findstr 按字面文本核对两个标记，不执行 XML 节点级的权限策略判断。
findstr /c:"requireAdministrator" "%EXTRACTED%" >nul
if errorlevel 1 (
  echo ERROR: embedded manifest does not request administrator permissions.
  echo Extracted manifest: %EXTRACTED%
  exit /b 1
)
findstr /c:"PerMonitorV2" "%EXTRACTED%" >nul
if errorlevel 1 (
  echo ERROR: embedded manifest is missing PerMonitorV2.
  echo Extracted manifest: %EXTRACTED%
  exit /b 1
)
echo Verified embedded requireAdministrator and PerMonitorV2.
del /q "%EXTRACTED%"
exit /b 0
