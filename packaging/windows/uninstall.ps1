$ErrorActionPreference = 'Stop'
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) { throw 'Run this from an elevated (Administrator) PowerShell.' }
Unregister-ScheduledTask -TaskName 'quickdrop-sync' -Confirm:$false -ErrorAction SilentlyContinue
Stop-ScheduledTask -TaskName 'quickdrop-receiver' -ErrorAction SilentlyContinue
Unregister-ScheduledTask -TaskName 'quickdrop-receiver' -Confirm:$false -ErrorAction SilentlyContinue
Get-Process quickdrop -ErrorAction SilentlyContinue | Stop-Process -Force
Get-NetFirewallRule -DisplayName 'quickdrop' -ErrorAction SilentlyContinue | Remove-NetFirewallRule
Write-Host 'Removed the tasks and firewall rule. Your identity, devices and received files were left alone.'
