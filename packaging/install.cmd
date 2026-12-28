@echo off
rem Double-click this file to install git-zippy. It runs install.ps1, which
rem Windows would otherwise refuse to start; the setting is for this run only.
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1" %*
set "code=%errorlevel%"
rem Keep the window open when started by a double-click, not from a terminal.
echo %cmdcmdline% | find /i "%~nx0" >nul && if "%ZIPPY_NO_PAUSE%"=="" pause
exit /b %code%
