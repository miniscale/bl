@echo off
setlocal
rem 从脚本目录构建，避免调用者的当前目录影响相对路径。
cd /d "%~dp0" || exit /b 1
rem Use a writable test directory even if the system TEMP is restricted.
set "TEMP=%CD%\target\tmp"
set "TMP=%TEMP%"
if not exist "%TEMP%" mkdir "%TEMP%" || exit /b 1
if not defined CARGO_BUILD_JOBS set "CARGO_BUILD_JOBS=4"
if not defined CARGO_PROFILE_DEV_DEBUG set "CARGO_PROFILE_DEV_DEBUG=0"
if not defined CARGO_PROFILE_TEST_DEBUG set "CARGO_PROFILE_TEST_DEBUG=0"
if not defined CARGO_INCREMENTAL set "CARGO_INCREMENTAL=0"
call "%~dp0msvc-env.cmd" || exit /b 1
where cargo >nul 2>nul
if errorlevel 1 (
  echo Rust Cargo was not found. Install Rust, reopen your terminal, and run this file again.
  exit /b 1
)
if /i "%~1"=="--debug" goto debug
if not "%~1"=="" if /i not "%~1"=="--test" (
  echo Usage: build.cmd [--test ^| --debug]
  exit /b 2
)
rem 默认先运行测试，再生成发布程序；未指定离线模式，依赖未缓存时 Cargo 可能访问网络。
cargo test --locked
if errorlevel 1 exit /b 1
if /i "%~1"=="--test" exit /b 0
cargo build --release --locked
if errorlevel 1 exit /b 1
if defined CARGO_TARGET_DIR (
  set "BILI_RELEASE_EXE=%CARGO_TARGET_DIR%\release\bili-lottery-desktop.exe"
) else (
  set "BILI_RELEASE_EXE=%CD%\target\release\bili-lottery-desktop.exe"
)
rem Verify the manifest on a staging copy before replacing the installed program.
if not exist "dist" mkdir "dist" || exit /b 1
set "STAGED=%CD%\dist\bili-lottery-desktop.new.exe"
copy /b /y "%BILI_RELEASE_EXE%" "%STAGED%" >nul || exit /b 1
mt.exe -nologo -manifest "%~dp0app.manifest" "-outputresource:%STAGED%;#1"
if errorlevel 1 exit /b 1
call "%~dp0verify-admin-manifest.cmd" "%STAGED%" || exit /b 1
move /y "%STAGED%" "%CD%\dist\bili-lottery-desktop.exe" >nul || exit /b 1
echo Built: "%CD%\dist\bili-lottery-desktop.exe"
exit /b 0

:debug
rem 调试分支只编译，不替换 GPUI 清单，便于普通权限下检查预览。
cargo build --locked
exit /b %errorlevel%
