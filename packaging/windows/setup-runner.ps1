<#
.SYNOPSIS
  Make this machine a GitHub Actions runner for the quicdrop repo, so the "deploy" workflow can build the
  newest commit here and install it, with no manual steps.
.DESCRIPTION
  Run from an elevated PowerShell:
      .\packaging\windows\setup-runner.ps1 -Node bethel
  The registration token is fetched with `gh` (or pass -Token <token> from the repository's runner settings).
  The runner is a Windows service that logs on as YOU (it needs your Rust toolchain and has to restart your
  QuicDrop task), so it asks for your Windows password once; Windows keeps it for the service. Pass it
  non-interactively in the QD_RUNNER_PASSWORD environment variable instead if you must.
  With -AsTask no password is needed: the runner is started by a scheduled task whenever you log on instead.
  The workflow targets this machine by the label qd-<Node>.
#>
param(
    [Parameter(Mandatory)][string]$Node,
    [string]$Token,
    [switch]$AsTask,   # no password: start the runner at your logon with a scheduled task instead of a service
    [string]$Repo = 'https://github.com/jdmldm1/quicdrop',
    [string]$Dir = (Join-Path $env:USERPROFILE 'actions-runner-quicdrop')
)
$ErrorActionPreference = 'Stop'
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) { throw 'Run this from an elevated (Administrator) PowerShell.' }

if (-not $Token) {
    # Ask GitHub for one, with the `gh` login of whoever runs this (needs admin rights on the repository).
    $Token = (& gh api -X POST "repos/$($Repo -replace '^https://github.com/','')/actions/runners/registration-token" --jq .token)
    if (-not $Token) { throw 'no -Token given and `gh` could not make one (run `gh auth login` first)' }
}
$account = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$password = $env:QD_RUNNER_PASSWORD
if (-not $password -and -not $AsTask) {
    $secure = Read-Host "Windows password for $account (kept by Windows for the runner service; use -AsTask to skip it)" -AsSecureString
    $password = [Runtime.InteropServices.Marshal]::PtrToStringAuto([Runtime.InteropServices.Marshal]::SecureStringToBSTR($secure))
}

if (-not (Test-Path (Join-Path $Dir 'config.cmd'))) {
    $release = Invoke-RestMethod 'https://api.github.com/repos/actions/runner/releases/latest'
    $version = $release.tag_name.TrimStart('v')
    New-Item -ItemType Directory -Force $Dir | Out-Null
    $zip = Join-Path $Dir 'runner.zip'
    Invoke-WebRequest "https://github.com/actions/runner/releases/download/v$version/actions-runner-win-x64-$version.zip" -OutFile $zip
    Expand-Archive $zip -DestinationPath $Dir -Force
    Remove-Item $zip
}
Push-Location $Dir
try {
    # A half-finished earlier attempt leaves a registration behind; clear it so this run can configure afresh.
    if (Test-Path (Join-Path $Dir '.runner')) { & .\config.cmd remove --token $Token | Out-Null }
    if ($AsTask) {
        & .\config.cmd --unattended --replace --url $Repo --token $Token --name "$Node-quicdrop" --labels "quicdrop,qd-$Node" --work _work
        if ($LASTEXITCODE) { throw "config.cmd failed ($LASTEXITCODE)" }
        # No password needed: a task that starts the runner whenever you log on (the runner then lives while you are logged in).
        $act = New-ScheduledTaskAction -Execute (Join-Path $Dir 'run.cmd') -WorkingDirectory $Dir
        $trg = New-ScheduledTaskTrigger -AtLogOn -User $account
        $set = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 99 -RestartInterval (New-TimeSpan -Minutes 1)
        Register-ScheduledTask -TaskName quicdrop-runner -Action $act -Trigger $trg -Settings $set -User $account -RunLevel Limited -Force | Out-Null
        Start-ScheduledTask -TaskName quicdrop-runner
    } else {
        & .\config.cmd --unattended --replace --url $Repo --token $Token --name "$Node-quicdrop" --labels "quicdrop,qd-$Node" --work _work `
            --runasservice --windowslogonaccount $account --windowslogonpassword $password
        if ($LASTEXITCODE) { throw "config.cmd failed ($LASTEXITCODE)" }
    }
} finally { Pop-Location }
Write-Host "Runner $Node-quicdrop is installed (label qd-$Node) as a service in $Dir."
