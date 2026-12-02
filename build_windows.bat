@echo off
setlocal
cd /d "%~dp0"

where rustup.exe >nul 2>nul
if errorlevel 1 (
    echo ERROR: rustup was not found. Install Rust from https://rustup.rs/ and reopen this terminal.
    exit /b 1
)

set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
if not exist "%VSWHERE%" (
    echo ERROR: Visual Studio Installer was not found.
    echo Install Visual Studio Build Tools with the "Desktop development with C++" workload and a Windows SDK.
    exit /b 1
)

set "VS_INSTALL="
for /f "usebackq tokens=*" %%I in (`"%VSWHERE%" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "VS_INSTALL=%%I"
if not defined VS_INSTALL (
    echo ERROR: The MSVC C++ x64 compiler is not installed.
    echo In Visual Studio Installer, choose Build Tools ^> Modify ^> Workloads, select "Desktop development with C++",
    echo ensure the MSVC x64/x86 build tools and a Windows SDK are selected, then apply the changes.
    exit /b 1
)

if not exist "%VS_INSTALL%\Common7\Tools\VsDevCmd.bat" (
    echo ERROR: Visual Studio's developer command setup was not found at "%VS_INSTALL%".
    echo Repair or modify the Visual Studio Build Tools installation, then try again.
    exit /b 1
)

call "%VS_INSTALL%\Common7\Tools\VsDevCmd.bat" -arch=x64 -host_arch=x64 >nul
if errorlevel 1 (
    echo ERROR: Could not initialize the Visual Studio x64 build environment.
    echo Repair or modify the Visual Studio Build Tools installation, then try again.
    exit /b 1
)

where cl.exe >nul 2>nul
if errorlevel 1 (
    echo ERROR: MSVC was detected but cl.exe is unavailable after environment setup.
    echo Repair the Visual Studio Build Tools installation and ensure the MSVC x64/x86 build tools are installed.
    exit /b 1
)

where rc.exe >nul 2>nul
if errorlevel 1 (
    echo ERROR: The Windows SDK resource compiler was not found.
    echo In Visual Studio Installer, choose Build Tools ^> Modify ^> Individual components and install a Windows SDK.
    exit /b 1
)

where perl.exe >nul 2>nul
if errorlevel 1 (
    echo ERROR: Perl was not found. Install Strawberry Perl and add perl.exe to PATH.
    exit /b 1
)

rustup toolchain install stable-x86_64-pc-windows-msvc --profile minimal
if errorlevel 1 (
    echo ERROR: Could not install the Rust MSVC toolchain.
    exit /b 1
)

cargo +stable-x86_64-pc-windows-msvc build --release
if errorlevel 1 (
    echo ERROR: Release build failed.
    exit /b 1
)

echo.
echo Build complete: "%~dp0target\release\kikaifintech.exe"
exit /b 0
