@echo off
rem Called inside the caller's setlocal so SDK paths remain available.
where cl.exe >nul 2>&1 && where rc.exe >nul 2>&1 && where mt.exe >nul 2>&1 && where fxc.exe >nul 2>&1 && exit /b 0
if defined BILI_VS_DIR goto setup
set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
if exist "%VSWHERE%" for /f "usebackq delims=" %%V in (`"%VSWHERE%" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "BILI_VS_DIR=%%V"
if not defined BILI_VS_DIR if defined VSINSTALLDIR set "BILI_VS_DIR=%VSINSTALLDIR%"
rem An unregistered Visual Studio installation may be on the project drive.
if not defined BILI_VS_DIR set "BILI_VS_DIR=%~d0\Microsoft Visual Studio\18\Community"
:setup
if not exist "%BILI_VS_DIR%\Common7\Tools\VsDevCmd.bat" (
  echo Open an x64 Developer Command Prompt or set BILI_VS_DIR to your Visual Studio installation.
  exit /b 1
)
set "VC_VERSION="
for /d %%V in ("%BILI_VS_DIR%\VC\Tools\MSVC\14.44.*") do if exist "%%V\bin\Hostx64\x64\cl.exe" set "VC_VERSION=-vcvars_ver=14.44"
call "%BILI_VS_DIR%\Common7\Tools\VsDevCmd.bat" -no_logo -arch=x64 -host_arch=x64 %VC_VERSION%
if errorlevel 1 exit /b 1
for %%T in (cl.exe rc.exe fxc.exe mt.exe) do where %%T >nul 2>&1 || (
  echo Missing %%T. Install MSVC x64 and the Windows SDK.
  exit /b 1
)
exit /b 0
