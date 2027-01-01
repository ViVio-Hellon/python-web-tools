@echo off
rem  Make the distribution folder (see scripts\make_dist.ps1).
rem  ASCII only: cmd.exe reads .bat with the console code page.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0make_dist.ps1" %*
set RC=%ERRORLEVEL%
pause
exit /b %RC%
