@echo off
setlocal
rem Test and build the release EXE, then package setup and portable editions.
powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0packaging\package.ps1" %*
exit /b %errorlevel%
