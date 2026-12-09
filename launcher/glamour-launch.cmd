@echo off
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "%~dp0glamour-launch.ps1" -- %*
exit /b %ERRORLEVEL%
