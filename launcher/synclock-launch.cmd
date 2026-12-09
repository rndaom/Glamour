@echo off
setlocal
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0synclock-launch.ps1" -- %*
exit /b %ERRORLEVEL%
