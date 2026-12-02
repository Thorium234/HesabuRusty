@echo off
setlocal
cd /d "%~dp0"

set "APP_VERSION=%~1"
if not defined APP_VERSION (
    for /f "tokens=3" %%V in ('findstr /b /c:"version = " "%~dp0Cargo.toml"') do set "APP_VERSION=%%~V"
)
if not defined APP_VERSION (
    echo ERROR: Could not determine the app version. Pass it as the first argument.
    exit /b 1
)

echo Packaging Kikai FinTech %APP_VERSION%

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

"%ISCC_EXE%" /DAppVersion=%APP_VERSION% "%~dp0installer\kikaifintech.iss"
if errorlevel 1 (
    echo ERROR: Inno Setup packaging failed.
    exit /b 1
)

echo.
echo Installer created: "%~dp0dist\KikaiFinTech-Setup-%APP_VERSION%.exe"
exit /b 0
