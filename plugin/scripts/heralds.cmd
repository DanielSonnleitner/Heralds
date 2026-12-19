@echo off
rem The same as the heralds script next to it, for programs that start us without Git Bash.
setlocal
if defined HERALDS_BIN set "program=%HERALDS_BIN%" & goto run
set "file="
for /f "usebackq tokens=1,2" %%a in (`findstr /l "windows-x86_64.exe" "%~dp0release.txt"`) do set "expected=%%a" & set "file=%%b"
if not defined file set "program=heralds" & goto run
set "program=%LOCALAPPDATA%\heralds\%file%"
if exist "%program%" goto run
if "%~1"=="hook" exit /b 0
rem Reads nothing and prints nothing, because both channels belong to the agent.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0download.ps1" "%file%" "%expected%" "%program%" <nul 1>&2
if errorlevel 1 exit /b 1
:run
"%program%" %*
