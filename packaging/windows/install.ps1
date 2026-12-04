<#
.SYNOPSIS
  Install QuicDrop (qd) as a background receiver that starts at boot and restarts if it stops.
.DESCRIPTION
  Run from an elevated PowerShell, from the repo, after `cargo build --release`:
      .\packaging\windows\install.ps1
  Receives into %USERPROFILE%\quicdrop\received on UDP 4455.

  This is a Scheduled Task, not a Windows Service. A plain console program cannot be a
  service without a wrapper, and a service runs as SYSTEM, which would use a different
  identity (certificate) than the one listed in devices.txt. The task runs as YOU.
#>
param([string]$Out = (Join-Path $env:USERPROFILE 'quicdrop\received'))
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
# Upload page on the Tailscale address only (not the LAN). Skipped if Tailscale is not found.
$tsIp = if (Get-Command tailscale -ErrorAction SilentlyContinue) { (& tailscale ip -4 2>$null | Select-Object -First 1) }
$http = if ($tsIp) { " --http ${tsIp}:4456" } else { '' }
$taskArgs = "/c `"`"$exe`" --config-dir `"$cfg`" recv --out `"$Out`"$http >> `"$log`" 2>&1`""
$action = New-ScheduledTaskAction -Execute 'cmd.exe' -Argument $taskArgs
$trigger = New-ScheduledTaskTrigger -AtStartup
# S4U: runs as you whether or not you are logged on, without storing your password.
$principal = New-ScheduledTaskPrincipal -UserId ([Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType S4U -RunLevel Limited
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
    -StartWhenAvailable -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) `
    -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Force | Out-Null

# Inbound UDP 4455 (transfers), TCP 4456 (upload page) and UDP 4457 (only used while `qd pair` waits),
# only from Tailscale addresses.
foreach ($name in 'quickdrop', 'QuicDrop') {
    Get-NetFirewallRule -DisplayName $name -ErrorAction SilentlyContinue | Remove-NetFirewallRule
}
foreach ($rule in @(@('UDP', 4455), @('TCP', 4456), @('UDP', 4457))) {
    New-NetFirewallRule -DisplayName 'QuicDrop' -Direction Inbound -Protocol $rule[0] -LocalPort $rule[1] `
        -RemoteAddress 100.64.0.0/10 -Program $exe -Action Allow -Profile Any | Out-Null
}

# Keep the shared devices file fresh: `qd sync` (git pull) every 5 minutes.
# The receiver re-reads the file itself, so new devices are trusted seconds after the pull.
# This one runs as you while you are logged in (not S4U): git needs your saved GitHub
# credentials, which Windows only unlocks in a real logon session.
$syncTask = 'quicdrop-sync'
$devices = (& $exe --config-dir $cfg devices show) -join ''
if ($devices -match '^[A-Za-z]:\\|^\\\\') {
    $syncCmd = "& '$exe' --config-dir '$cfg' sync *>> '$log'"
    $syncAction = New-ScheduledTaskAction -Execute 'powershell.exe' `
        -Argument "-NoProfile -NonInteractive -WindowStyle Hidden -Command `"$syncCmd`""
    $syncTrigger = New-ScheduledTaskTrigger -Once -At (Get-Date) -RepetitionInterval (New-TimeSpan -Minutes 5) -RepetitionDuration (New-TimeSpan -Days 3650)
    $syncPrincipal = New-ScheduledTaskPrincipal -UserId ([Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType Interactive -RunLevel Limited
    $syncSettings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable `
        -ExecutionTimeLimit (New-TimeSpan -Minutes 2) -MultipleInstances IgnoreNew
    Register-ScheduledTask -TaskName $syncTask -Action $syncAction -Trigger $syncTrigger -Principal $syncPrincipal -Settings $syncSettings -Force | Out-Null
    Write-Host "Device list: pulled from $(Split-Path $devices) every 5 minutes (task $syncTask)"
} else {
    Unregister-ScheduledTask -TaskName $syncTask -Confirm:$false -ErrorAction SilentlyContinue
    Write-Host "No devices file set, so no sync task. Run: qd devices set <devices.txt>, then re-run this script."
}

Start-ScheduledTask -TaskName $taskName
Start-Sleep -Seconds 2
Write-Host "Task state : $((Get-ScheduledTask -TaskName $taskName).State)"
Write-Host "Receiving  : $Out  (UDP 4455, Tailscale addresses only)"
Write-Host "Upload page: $(if ($tsIp) { "http://${tsIp}:4456  (open the link from ``qd link``; it carries the page password)" } else { 'off (Tailscale not found)' })"
Write-Host "Pair a new device with a QR code: qd pair      Check the device-list sync: qd status"
Write-Host "Log        : $log"
if (Test-Path $log) { Get-Content $log -Tail 5 }
Write-Host "`nUpgrade: git pull; cargo build --release; re-run this script."
Write-Host "Remove  : .\packaging\windows\uninstall.ps1"
