@echo off
setlocal
rem 从脚本目录构建，避免调用者的当前目录影响相对路径。
cd /d "%~dp0" || exit /b 1
rem 测试与编译共用项目内的临时目录，避免系统临时目录不可写。
set "TEMP=%CD%\target\tmp"
set "TMP=%TEMP%"
if not exist "%TEMP%" mkdir "%TEMP%" || exit /b 1
rem 默认限制并行度并减少调试与增量产物；调用方已设置的 Cargo 环境选项优先。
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
rem 仅发布工作流的 build 作业单独编译；同次运行的 test 作业必须在打包前通过。
if /i "%~1"=="--ci-release" if "%GITHUB_ACTIONS%"=="true" if "%GITHUB_JOB%"=="build" goto release
rem 本地仍默认先测试；--test 运行测试后退出，--debug 只编译调试版。
if /i "%~1"=="--debug" goto debug
if not "%~1"=="" if /i not "%~1"=="--test" (
  echo Usage: build.cmd [--test ^| --debug]
  exit /b 2
)
rem 默认先运行测试，再生成发布程序；未指定离线模式，依赖未缓存时 Cargo 可能访问网络。
cargo test --locked
if errorlevel 1 exit /b 1
if /i "%~1"=="--test" exit /b 0
:release
cargo build --release --locked
if errorlevel 1 exit /b 1
rem 发布副本从 Cargo 的实际目标目录获取，兼容调用方自定义 CARGO_TARGET_DIR。
if defined CARGO_TARGET_DIR (
  set "BILI_RELEASE_EXE=%CARGO_TARGET_DIR%\release\bili-lottery-desktop.exe"
) else (
  set "BILI_RELEASE_EXE=%CD%\target\release\bili-lottery-desktop.exe"
)
rem 在发布副本上写入并回读清单，验证通过后才替换 dist 中的程序。
rem Cargo 产物保持原样，写入或校验失败时也能保留上次发布的程序。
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
