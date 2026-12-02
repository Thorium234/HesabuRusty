@echo off
setlocal
cd /d "%~dp0"

call "%~dp0build_windows.bat"
if errorlevel 1 exit /b 1

if not defined ISCC_EXE set "ISCC_EXE=%ISCC%"
if not defined ISCC_EXE (
    where ISCC.exe >nul 2>nul
    if not errorlevel 1 set "ISCC_EXE=ISCC.exe"
)
if not defined ISCC_EXE if exist "%ProgramFiles(x86)%\Inno Setup 6\ISCC.exe" set "ISCC_EXE=%ProgramFiles(x86)%\Inno Setup 6\ISCC.exe"
if not defined ISCC_EXE if exist "%ProgramFiles%\Inno Setup 6\ISCC.exe" set "ISCC_EXE=%ProgramFiles%\Inno Setup 6\ISCC.exe"

if not defined ISCC_EXE (
    echo ERROR: Inno Setup 6 compiler ISCC.exe was not found.
    echo Install Inno Setup 6, add ISCC.exe to PATH, or set ISCC to its full path.
    exit /b 1
)

"%ISCC_EXE%" /DAppVersion=1.0.0 "%~dp0installer\kikaifintech.iss"
if errorlevel 1 (
    echo ERROR: Inno Setup packaging failed.
    exit /b 1
)

echo.
echo Installer created in "%~dp0dist".
exit /b 0
