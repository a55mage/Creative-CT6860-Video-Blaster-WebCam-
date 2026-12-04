#Requires -RunAsAdministrator
<#
  Installs the "WebCam Go" virtual camera (Windows 11).

  1. copies wcgo_vcam.dll and wcgo-vcam-setup.exe to C:\Program Files\wcgo
     (the Windows camera services cannot read DLLs inside a user profile)
  2. registers the media source (regsvr32, HKLM)
  3. creates the permanent virtual camera for all users

  Diagnostics are written to C:\ProgramData\wcgo\vcam.log.
  To uninstall: .\install-vcam.ps1 -Uninstall
#>
param(
    [switch]$Uninstall,
    [string]$Source = (Join-Path $PSScriptRoot "..\target\release")
)

$ErrorActionPreference = "Stop"
$dest = Join-Path $env:ProgramFiles "wcgo"
$logDir = Join-Path $env:ProgramData "wcgo"
$dll = Join-Path $dest "wcgo_vcam.dll"
$setup = Join-Path $dest "wcgo-vcam-setup.exe"

if ($Uninstall) {
    if (Test-Path $setup) { & $setup remove }
    if (Test-Path $dll) { & regsvr32.exe /s /u $dll; Write-Host "Media source unregistered." }
    Write-Host "Done. You can delete $dest (restart first if the DLL is in use)."
    return
}

foreach ($f in "wcgo_vcam.dll", "wcgo-vcam-setup.exe") {
    if (-not (Test-Path (Join-Path $Source $f))) {
        throw "$f not found in $Source - build first with: cargo build --release -p wcgo-vcam"
    }
}

New-Item -ItemType Directory -Force $dest | Out-Null
Copy-Item (Join-Path $Source "wcgo_vcam.dll") $dest -Force
Copy-Item (Join-Path $Source "wcgo-vcam-setup.exe") $dest -Force
Write-Host "Copied to $dest"

# log folder writable by the Frame Server service (LOCAL SERVICE)
New-Item -ItemType Directory -Force $logDir | Out-Null
& icacls.exe $logDir /grant "*S-1-5-19:(OI)(CI)M" | Out-Null

$p = Start-Process regsvr32.exe -ArgumentList "/s", "`"$dll`"" -Wait -PassThru
if ($p.ExitCode -ne 0) { throw "regsvr32 failed with code $($p.ExitCode)" }
Write-Host "Media source registered."

& $setup install
if ($LASTEXITCODE -ne 0) { throw "creating the virtual camera failed" }
Write-Host ""
Write-Host "Open the Windows Camera app (or Teams, Zoom, a browser...) and pick 'WebCam Go'."
