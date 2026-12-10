<#
.SYNOPSIS
    Installs, upgrades or uninstalls Whisk for the current user. Never needs admin rights.

.DESCRIPTION
    Install / upgrade:
      1. Stops a running Whisk that runs from the install folder (asks it to quit, then
         ends it after 3 seconds). Copies of Whisk running from anywhere else are left alone.
      2. Copies whisk.exe to %LOCALAPPDATA%\Whisk\whisk.exe.
      3. Sets HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Whisk (unless -NoAutostart).
      4. Starts Whisk (unless -NoStart).
    Uninstall (-Uninstall): stops it, removes the Run value and the exe. Your config in
    %APPDATA%\Whisk and the logs stay unless -Purge is given.
    Only HKCU is touched. No services, no scheduled tasks, no UAC prompt.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File install.ps1
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File install.ps1 -Uninstall -Purge
#>
[CmdletBinding()]
param(
    [switch]$Uninstall,
    # The whisk.exe to install. Default: next to this script.
    [string]$Source = '',
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Whisk'),
    # Instance name (tests use their own); "default" for normal use.
    [ValidatePattern('^[A-Za-z0-9_-]{1,32}$')]
    [string]$Instance = 'default',
    [switch]$NoAutostart,
    [switch]$NoStart,
    # With -Uninstall: also delete the config folder and the logs.
    [switch]$Purge
)

$ErrorActionPreference = 'Stop'
if (-not $Source) { $Source = Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Path) 'whisk.exe' }
$exe = Join-Path $InstallDir 'whisk.exe'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$instanceArgs = if ($Instance -eq 'default') { @() } else { @('--instance', $Instance) }
# Must match shell::autostart::command_for so the tray menu shows the checkmark.
$runCommand = if ($Instance -eq 'default') { "`"$exe`"" } else { "`"$exe`" --instance $Instance" }

function Get-InstalledWhisk {
    $full = [IO.Path]::GetFullPath($exe)
    Get-CimInstance Win32_Process -Filter "Name='whisk.exe'" |
        Where-Object { $_.ExecutablePath -and ([IO.Path]::GetFullPath($_.ExecutablePath) -ieq $full) }
}

function Stop-Whisk {
    if (-not (Get-InstalledWhisk)) { return }
    Write-Host 'Stopping the running Whisk...'
    try { & $exe ctl quit @instanceArgs 2>$null | Out-Null } catch { }
    $deadline = (Get-Date).AddSeconds(3)
    while ((Get-InstalledWhisk) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 100 }
    foreach ($p in @(Get-InstalledWhisk)) {
        # Safe: Windows removes a process's keyboard hook when the process ends.
        Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
    }
    $deadline = (Get-Date).AddSeconds(3)
    while ((Get-InstalledWhisk) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 100 }
    if (Get-InstalledWhisk) { throw "Whisk is still running from $exe; close it from the tray and try again." }
}

if ($Uninstall) {
    Stop-Whisk
    if (Get-ItemProperty -Path $runKey -Name 'Whisk' -ErrorAction SilentlyContinue) {
        Remove-ItemProperty -Path $runKey -Name 'Whisk'
        Write-Host 'Removed Start with Windows.'
    }
    if (Test-Path $exe) { Remove-Item $exe -Force; Write-Host "Removed $exe" }
    if ($Purge) {
        foreach ($dir in @((Join-Path $env:APPDATA 'Whisk'), (Join-Path $InstallDir 'logs'))) {
            if (Test-Path $dir) { Remove-Item $dir -Recurse -Force; Write-Host "Removed $dir" }
        }
    }
    Write-Host 'Whisk is uninstalled.'
    return
}

if (-not (Test-Path $Source)) { throw "Cannot find $Source. Pass -Source <path to whisk.exe>." }
$srcFull = [IO.Path]::GetFullPath($Source)
if ($srcFull -ieq [IO.Path]::GetFullPath($exe)) { throw 'Source and destination are the same file.' }

Stop-Whisk
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
# Copy to a temporary name first so a failed copy never leaves a half-written exe.
$tmp = "$exe.new"
Copy-Item -LiteralPath $srcFull -Destination $tmp -Force
Move-Item -LiteralPath $tmp -Destination $exe -Force
Write-Host "Installed $exe"

if ($NoAutostart) {
    Remove-ItemProperty -Path $runKey -Name 'Whisk' -ErrorAction SilentlyContinue
} else {
    New-ItemProperty -Path $runKey -Name 'Whisk' -Value $runCommand -PropertyType String -Force | Out-Null
    Write-Host 'Whisk will start with Windows (turn off in the tray menu or Task Manager > Startup apps).'
}

if (-not $NoStart) {
    Start-Process -FilePath $exe -ArgumentList $instanceArgs
    Write-Host 'Whisk is running. Press Alt+Tab.'
}
