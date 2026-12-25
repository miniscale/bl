@echo off
rem 由调用方负责 setlocal，确保返回后仍能使用这里设置的编译器和 SDK 路径。
rem 四个工具均可用则沿用当前环境；cl 编译 C/C++，rc 编译资源，mt 校验清单，fxc 编译着色器。
where cl.exe >nul 2>&1 && where rc.exe >nul 2>&1 && where mt.exe >nul 2>&1 && where fxc.exe >nul 2>&1 && exit /b 0
rem 显式 BILI_VS_DIR 优先，其次查询已安装工具链，再考虑当前 VS 环境和盘符回退路径。
set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
if defined BILI_VS_DIR goto setup
if exist "%VSWHERE%" for /f "usebackq delims=" %%V in (`"%VSWHERE%" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "BILI_VS_DIR=%%V"
if not defined BILI_VS_DIR if defined VSINSTALLDIR set "BILI_VS_DIR=%VSINSTALLDIR%"
rem 未找到已注册的安装目录时，尝试脚本所在盘的社区版安装路径。
if not defined BILI_VS_DIR set "BILI_VS_DIR=%~d0\Microsoft Visual Studio\18\Community"
:setup
if not exist "%BILI_VS_DIR%\Common7\Tools\VsDevCmd.bat" (
  echo Open an x64 Developer Command Prompt or set BILI_VS_DIR to your Visual Studio installation.
  exit /b 1
)
rem VsDevCmd calls vswhere by name even when CMD excludes the current directory.
if exist "%VSWHERE%" for %%I in ("%VSWHERE%") do set "PATH=%%~dpI;%PATH%"
set "VC_VERSION="
rem 安装了 14.44 工具集时优先选用，否则交由开发环境脚本选择默认版本。
for /d %%V in ("%BILI_VS_DIR%\VC\Tools\MSVC\14.44.*") do if exist "%%V\bin\Hostx64\x64\cl.exe" set "VC_VERSION=-vcvars_ver=14.44"
call "%BILI_VS_DIR%\Common7\Tools\VsDevCmd.bat" -no_logo -arch=x64 -host_arch=x64 %VC_VERSION%
if errorlevel 1 exit /b 1
rem 开发环境脚本返回成功仍须逐项确认工具，避免后续构建才因缺少 SDK 组件失败。
for %%T in (cl.exe rc.exe fxc.exe mt.exe) do where %%T >nul 2>&1 || (
  echo Missing %%T. Install MSVC x64 and the Windows SDK.
  exit /b 1
)
exit /b 0
