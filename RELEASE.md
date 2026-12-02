# Building and releasing

## Build on Windows

Install Rust, Visual Studio Build Tools with the **Desktop development with C++** workload and a
Windows SDK, Strawberry Perl, and Inno Setup 6. The build scripts initialize the Visual Studio x64
compiler environment automatically and can be run from a regular PowerShell or Command Prompt.

To build the release executable:

```bat
build_windows.bat
```

The executable is written to `target\release\kikaifintech.exe`.

To create an installer using the version in `Cargo.toml`:

```bat
build_installer.bat
```

To use a specific installer version instead:

```bat
build_installer.bat 1.2.3
```

The installer is written to `dist\KikaiFinTech-Setup-<version>.exe`. It creates a Start Menu shortcut
and optionally a desktop shortcut. Uninstalling the program leaves its database and other files in
`%LOCALAPPDATA%\KikaiFinTech` untouched.

## Publish a GitHub release

The workflow at `.github/workflows/installer.yml` builds and publishes Windows installers when a
`vMAJOR.MINOR.PATCH` tag is pushed. For example, after the release commit is on `main`:

```powershell
git checkout main
git pull origin main
git tag v1.2.3
git push origin v1.2.3
```

In GitHub, follow the run under **Actions → Windows installer**. The workflow validates the tag,
builds the installer with version `1.2.3`, and creates a GitHub Release with generated notes and the
installer attached. If that release already exists, rerunning the workflow replaces its installer
asset.

Use the next version tag for each release. The tag determines the installer and GitHub Release
version; it does not change the `version` field in `Cargo.toml`.
