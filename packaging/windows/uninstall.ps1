$ErrorActionPreference = 'Stop'
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) { throw 'Run this from an elevated (Administrator) PowerShell.' }
# Current names, and the pre-rename "quickdrop" ones in case an old install is still around.
foreach ($task in 'quicdrop-sync', 'quicdrop-receiver', 'quickdrop-sync', 'quickdrop-receiver') {
    Stop-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName $task -Confirm:$false -ErrorAction SilentlyContinue
}
Get-Process qd, quickdrop -ErrorAction SilentlyContinue | Stop-Process -Force
foreach ($name in 'QuicDrop', 'quickdrop') {
    Get-NetFirewallRule -DisplayName $name -ErrorAction SilentlyContinue | Remove-NetFirewallRule
}
Write-Host 'Removed the tasks and firewall rule. Your identity, devices and received files were left alone.'
