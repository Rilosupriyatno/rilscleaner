# Install RilsCleaner and a shortcut in the Start menu. Needs: Rust (rustup).
# Run from PowerShell:  powershell -ExecutionPolicy Bypass -File scripts\install-windows.ps1
# Close RilsCleaner first when updating: Windows locks a running .exe.
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
cargo install --path . --locked --quiet --force
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$root = $env:CARGO_INSTALL_ROOT
if (-not $root) { $root = $env:CARGO_HOME }
if (-not $root) { $root = Join-Path $env:USERPROFILE ".cargo" }
$exe = Join-Path $root "bin\rilscleaner.exe"
$data = Join-Path $env:LOCALAPPDATA "RilsCleaner"
New-Item -ItemType Directory -Force -Path $data | Out-Null
$ico = Join-Path $data "rilscleaner.ico"
Copy-Item "assets\icon.ico" $ico -Force
$lnk = Join-Path ([Environment]::GetFolderPath("Programs")) "RilsCleaner.lnk"
$sh = (New-Object -ComObject WScript.Shell).CreateShortcut($lnk)
$sh.TargetPath = $exe
$sh.IconLocation = $ico
$sh.Description = "Uninstaller, pencari file besar, dan monitor proses"
$sh.Save()
Write-Host "RilsCleaner terpasang di Start menu."
