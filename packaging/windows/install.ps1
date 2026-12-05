<#
.SYNOPSIS
  Install QuicDrop (qd) as a background receiver that starts at boot and restarts if it stops.
.DESCRIPTION
  Run from an elevated PowerShell, from the repo, after `cargo build --release`:
      .\packaging\windows\install.ps1
  Receives into %USERPROFILE%\quicdrop\received on UDP 4455.

  This is a Scheduled Task, not a Windows Service. A plain console program cannot be a
  service without a wrapper, and a service runs as SYSTEM, which would use a different
  identity (certificate) than the one your other devices trust. The task runs as YOU.
#>
param(
    [string]$Out = (Join-Path $env:USERPROFILE 'quicdrop\received'),
    # Who may reach this device through the firewall: Tailscale plus your own subnet by default.
    # Use 'Any' to also allow other subnets (an office network with several VLANs, say).
    [string]$AllowFrom = '100.64.0.0/10,LocalSubnet',
    # Where to serve the upload web page, e.g. 192.168.1.20:4456. Default: the Tailscale address if
    # there is one, otherwise no web page.
    [string]$Http = '',
    # Share the clipboard with your other devices: received text is put on this PC's clipboard (a task that runs in your
    # desktop session). -ClipboardTo 'phone,bethel' also sends everything you copy to those devices (off by default).
    [switch]$Clipboard,
    # A tray icon (started at logon) with Send files / Send clipboard / Open send window. On by default; -NoTray removes it.
    [switch]$NoTray,
    [string]$ClipboardTo = ''
)
$ErrorActionPreference = 'Stop'

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) { throw 'Run this from an elevated (Administrator) PowerShell.' }

$repo = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$built = Join-Path $repo 'target\release\qd.exe'
if (-not (Test-Path $built)) { throw "Build first: cargo build --release  (missing $built)" }

$taskName = 'quicdrop-receiver'
$binDir = Join-Path $env:LOCALAPPDATA 'quicdrop\bin'
$exe = Join-Path $binDir 'qd.exe'
$cfg = Join-Path $env:APPDATA 'quicdrop'      # resolved now, as you, and passed explicitly
$log = Join-Path $env:LOCALAPPDATA 'quicdrop\receiver.log'

# Upgrading from the pre-rename "quickdrop": remove its tasks, processes and files, and carry the
# identity (so the fingerprint is unchanged) and the received files over.
foreach ($old in 'quickdrop-receiver', 'quickdrop-sync') {
    if (Get-ScheduledTask -TaskName $old -ErrorAction SilentlyContinue) {
        Stop-ScheduledTask -TaskName $old -ErrorAction SilentlyContinue
        Unregister-ScheduledTask -TaskName $old -Confirm:$false
    }
}
Get-Process quickdrop -ErrorAction SilentlyContinue | Stop-Process -Force
$oldCfg = Join-Path $env:APPDATA 'quickdrop'
$oldOut = Join-Path $env:USERPROFILE 'quickdrop'
$newOut = Join-Path $env:USERPROFILE 'quicdrop'
if ((Test-Path $oldCfg) -and -not (Test-Path $cfg)) { Move-Item $oldCfg $cfg }
if ((Test-Path $oldOut) -and -not (Test-Path $newOut)) { Move-Item $oldOut $newOut }
Remove-Item (Join-Path $env:LOCALAPPDATA 'quickdrop') -Recurse -Force -ErrorAction SilentlyContinue

# Stop a running copy so the binary can be replaced (re-running this script upgrades).
if (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue) {
    Stop-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
}
Get-Process qd -ErrorAction SilentlyContinue | Stop-Process -Force
New-Item -ItemType Directory -Force $binDir, $Out | Out-Null
Copy-Item $built $exe -Force

# Put `qd` on your PATH (user level, so no machine-wide change). New terminals pick it up.
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if (($userPath -split ';') -notcontains $binDir) {
    $newPath = if ($userPath) { "$userPath;$binDir" } else { $binDir }
    [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
}
if (($env:Path -split ';') -notcontains $binDir) { $env:Path += ";$binDir" }   # this window too
& $exe --config-dir $cfg id | Out-Null          # make sure the identity exists
& $exe --config-dir $cfg link --host localhost | Out-Null   # and the upload-page token

# cmd.exe so stdout/stderr land in a log file (a headless task has no console).
#
# Upload page: where you say (-Http), else on the Tailscale address, else off. Tailscale is optional.
$tsIp = if (Get-Command tailscale -ErrorAction SilentlyContinue) { (& tailscale ip -4 2>$null | Select-Object -First 1) }
$webAddr = if ($Http) { $Http } elseif ($tsIp) { "${tsIp}:4456" } else { '' }
$http = if ($webAddr) { " --http $webAddr" } else { '' }
$taskArgs = "/c `"`"$exe`" --config-dir `"$cfg`" recv --out `"$Out`"$http >> `"$log`" 2>&1`""
$action = New-ScheduledTaskAction -Execute 'cmd.exe' -Argument $taskArgs
$trigger = New-ScheduledTaskTrigger -AtStartup
# S4U: runs as you whether or not you are logged on, without storing your password.
$principal = New-ScheduledTaskPrincipal -UserId ([Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType S4U -RunLevel Limited
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
    -StartWhenAvailable -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) `
    -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Force | Out-Null

# Inbound UDP 4455 (transfers), TCP 4456 (upload page) UDP 4457 (only used while `qd pair` waits), UDP 5353 (finding devices on the network) and TCP 4458 (`qd share` links),
# only from $AllowFrom.
foreach ($name in 'quickdrop', 'QuicDrop') {
    Get-NetFirewallRule -DisplayName $name -ErrorAction SilentlyContinue | Remove-NetFirewallRule
}
foreach ($rule in @(@('UDP', 4455), @('TCP', 4456), @('UDP', 4457), @('UDP', 5353), @('TCP', 4458))) {
    New-NetFirewallRule -DisplayName 'QuicDrop' -Direction Inbound -Protocol $rule[0] -LocalPort $rule[1] `
        -RemoteAddress ($AllowFrom -split ',') -Program $exe -Action Allow -Profile Any | Out-Null
}

# The device list now syncs inside the receiver itself (over QuicDrop, every 30 seconds), so the old
# git-pull task is not needed any more.
Unregister-ScheduledTask -TaskName 'quicdrop-sync' -Confirm:$false -ErrorAction SilentlyContinue

Start-ScheduledTask -TaskName $taskName

# Right-click "Send to" entries for each paired device (the receiver keeps them up to date afterwards).
try { & $exe --config-dir $cfg sendto install | Out-Null } catch { Write-Host "Send to entries: $_" }

# Clipboard: a task in your desktop session (a console session has no clipboard).
$clipTask = 'quicdrop-clipboard'
if ($Clipboard) {
    $clipArgs = "clipd" + $(if ($ClipboardTo) { " --to $ClipboardTo" } else { '' })
    $clipAction = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -WindowStyle Hidden -Command `"& '$exe' --config-dir '$cfg' $clipArgs`""
    $clipTrigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
    $clipPrincipal = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" -LogonType Interactive -RunLevel Limited
    $clipSettings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 99 -RestartInterval (New-TimeSpan -Minutes 1)
    Register-ScheduledTask -TaskName $clipTask -Action $clipAction -Trigger $clipTrigger -Principal $clipPrincipal -Settings $clipSettings -Force | Out-Null
    Start-ScheduledTask -TaskName $clipTask
    Write-Host "Clipboard  : sharing on$(if ($ClipboardTo) { ", sending your copies to $ClipboardTo" } else { ' (receiving only)' })"
} elseif (Get-ScheduledTask -TaskName $clipTask -ErrorAction SilentlyContinue) {
    Stop-ScheduledTask -TaskName $clipTask -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName $clipTask -Confirm:$false
}
# Tray icon: a task in your desktop session, running tray.ps1 straight from this repo copy.
$trayTask = 'quicdrop-tray'
$trayScript = Join-Path $binDir 'tray.ps1'
if (-not $NoTray) {
    Copy-Item (Join-Path $PSScriptRoot 'tray.ps1') $trayScript -Force
    $trayAction = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$trayScript`" -Exe `"$exe`" -Config `"$cfg`" -Received `"$Out`""
    $trayTrigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
    $trayPrincipal = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" -LogonType Interactive -RunLevel Limited
    $traySettings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero)
    Register-ScheduledTask -TaskName $trayTask -Action $trayAction -Trigger $trayTrigger -Principal $trayPrincipal -Settings $traySettings -Force | Out-Null
    Stop-ScheduledTask -TaskName $trayTask -ErrorAction SilentlyContinue
    Start-ScheduledTask -TaskName $trayTask
    Write-Host "Tray icon  : on (right-click the QuicDrop icon near the clock)"
} elseif (Get-ScheduledTask -TaskName $trayTask -ErrorAction SilentlyContinue) {
    Stop-ScheduledTask -TaskName $trayTask -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName $trayTask -Confirm:$false
}
Start-Sleep -Seconds 2
Write-Host "Task state : $((Get-ScheduledTask -TaskName $taskName).State)"
Write-Host "Receiving  : $Out  (UDP 4455, reachable from: $AllowFrom)"
Write-Host "Upload page: $(if ($webAddr) { "http://$webAddr  (open the link from ``qd link``; it carries the page password)" } else { 'off (pass -Http <ip:4456> to turn it on)' })"
Write-Host "Pair a new device with a QR code: qd pair      The device list syncs by itself; check it with: qd status"
Write-Host "Log        : $log"
if (Test-Path $log) { Get-Content $log -Tail 5 }
Write-Host "`nUpgrade: git pull; cargo build --release; re-run this script."
Write-Host "Remove  : .\packaging\windows\uninstall.ps1"
