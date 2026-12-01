# Run this script from an Administrator PowerShell window to install the
# MSVC linker (link.exe), C++ Build Tools, and Windows 11 SDK required
# to compile NGA locally.

$ErrorActionPreference = 'Stop'

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    Write-Host "[!] Elevating to Administrator for Visual Studio Build Tools install..." -ForegroundColor Yellow
    Start-Process powershell -Verb RunAs -ArgumentList "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`""
    exit 0
}

Write-Host "=== Installing Visual Studio 2022 C++ Build Tools + Windows SDK ===" -ForegroundColor Cyan
winget install --id Microsoft.VisualStudio.2022.BuildTools `
    --accept-package-agreements --accept-source-agreements `
    --override "--quiet --wait --norestart --nocache --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"

if ($LASTEXITCODE -ne 0) {
    Write-Host "[!] winget exited with code $LASTEXITCODE. If VS Installer finished or needs a reboot, check link.exe availability." -ForegroundColor Red
    pause
    exit $LASTEXITCODE
}

Write-Host "`n[+] Visual Studio C++ Build Tools installed cleanly!" -ForegroundColor Green
Write-Host "Next step inside C:\Users\jva06\Downloads\NGA:" -ForegroundColor Cyan
Write-Host "    cargo build --release -p victory" -ForegroundColor White
pause
