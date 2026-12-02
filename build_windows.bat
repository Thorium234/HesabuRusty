@echo off
setlocal
cd /d "%~dp0"

where rustup.exe >nul 2>nul
if errorlevel 1 (
    echo ERROR: rustup was not found. Install Rust from https://rustup.rs/ and reopen this terminal.
    exit /b 1
)

where cl.exe >nul 2>nul
if errorlevel 1 (
    echo ERROR: MSVC C++ build tools were not found.
    echo Install Visual Studio Build Tools with the "Desktop development with C++" workload and a Windows SDK,
    echo then run this script from the x64 Native Tools Command Prompt for Visual Studio.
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
