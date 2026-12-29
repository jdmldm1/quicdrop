$ErrorActionPreference = 'Stop'
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) { throw 'Run this from an elevated (Administrator) PowerShell.' }
# Current names, and the pre-rename "quickdrop" ones in case an old install is still around.
$qd = Join-Path $env:LOCALAPPDATA 'quicdrop\bin\qd.exe'
if (Test-Path $qd) { try { & $qd sendto remove | Out-Null } catch { Write-Warning "could not remove the Send to entries: $_" } }   # the right-click Send to entries
foreach ($task in 'quicdrop-tray', 'quicdrop-clipboard', 'quicdrop-sync', 'quicdrop-receiver', 'quickdrop-sync', 'quickdrop-receiver') {
    Stop-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName $task -Confirm:$false -ErrorAction SilentlyContinue
}
Get-Process qd, quickdrop -ErrorAction SilentlyContinue | Stop-Process -Force
foreach ($name in 'QuicDrop', 'quickdrop') {
    Get-NetFirewallRule -DisplayName $name -ErrorAction SilentlyContinue | Remove-NetFirewallRule
}
# Take `qd` back off your user PATH.
$binDir = Join-Path $env:LOCALAPPDATA 'quicdrop\bin'
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if ($userPath) {
    $kept = ($userPath -split ';') | Where-Object { $_ -and $_ -ne $binDir }
    [Environment]::SetEnvironmentVariable('Path', ($kept -join ';'), 'User')
}
Write-Host 'Removed the tasks and firewall rule. Your identity, devices and received files were left alone.'
