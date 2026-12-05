<#
.SYNOPSIS
  QuicDrop tray icon: right-click it to send files or the clipboard to a paired device, open the send window,
  or open the received folder. Started at logon by install.ps1 (-Tray); can also be run by hand.
#>
param(
    [string]$Exe = (Join-Path $env:LOCALAPPDATA 'quicdrop\bin\qd.exe'),
    [string]$Config = (Join-Path $env:APPDATA 'quicdrop'),
    [string]$Received = (Join-Path $env:USERPROFILE 'quicdrop\received')
)
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()

# A small blue disc with a white down arrow, drawn here so there is no icon file to ship.
$bmp = New-Object System.Drawing.Bitmap 32, 32
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.SmoothingMode = 'AntiAlias'
$g.FillEllipse((New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(255, 37, 99, 235))), 1, 1, 30, 30)
$pen = New-Object System.Drawing.Pen ([System.Drawing.Color]::White), 3.5
$g.DrawLine($pen, 16, 7, 16, 20); $g.DrawLine($pen, 9, 14, 16, 21); $g.DrawLine($pen, 23, 14, 16, 21); $g.DrawLine($pen, 9, 26, 23, 26)
$g.Dispose()
$icon = [System.Drawing.Icon]::FromHandle($bmp.GetHicon())

$tray = New-Object System.Windows.Forms.NotifyIcon
$tray.Icon = $icon
$tray.Text = 'QuicDrop'
$tray.Visible = $true
$menu = New-Object System.Windows.Forms.ContextMenuStrip
$tray.ContextMenuStrip = $menu
$running = New-Object System.Collections.ArrayList   # @{ Proc; What } being waited on

function Get-Devices {
    # The Send to shortcuts are kept in step with the paired devices by the receiver, so they name them.
    $dir = Join-Path $env:APPDATA 'Microsoft\Windows\SendTo'
    Get-ChildItem $dir -Filter 'QuicDrop - *.lnk' -ErrorAction SilentlyContinue | ForEach-Object { $_.BaseName -replace '^QuicDrop - ', '' } | Sort-Object
}

function Start-Qd([string[]]$QdArgs, [string]$What) {
    $quoted = ($QdArgs | ForEach-Object { '"' + ($_ -replace '"', '\"') + '"' }) -join ' '
    $p = Start-Process -FilePath $Exe -ArgumentList "--config-dir `"$Config`" $quoted" -WindowStyle Hidden -PassThru
    [void]$running.Add(@{ Proc = $p; What = $What })
}

function Build-Menu {
    $menu.Items.Clear()
    $devices = @(Get-Devices)
    $sendFiles = New-Object System.Windows.Forms.ToolStripMenuItem 'Send files to'
    $sendClip = New-Object System.Windows.Forms.ToolStripMenuItem 'Send clipboard to'
    foreach ($d in $devices) {
        $name = $d
        $a = $sendFiles.DropDownItems.Add($name)
        $a.add_Click({
            param($s, $e)
            $dlg = New-Object System.Windows.Forms.OpenFileDialog
            $dlg.Multiselect = $true
            $dlg.Title = "Send to $($s.Text)"
            if ($dlg.ShowDialog() -eq 'OK') { Start-Qd (@('send', $s.Text) + $dlg.FileNames) "files to $($s.Text)" }
        })
        $b = $sendClip.DropDownItems.Add($name)
        $b.add_Click({ param($s, $e) Start-Qd @('clip', $s.Text) "clipboard to $($s.Text)" })
    }
    if ($devices.Count -eq 0) {
        $sendFiles.DropDownItems.Add('(no paired devices)').Enabled = $false
        $sendClip.DropDownItems.Add('(no paired devices)').Enabled = $false
    }
    [void]$menu.Items.Add($sendFiles)
    [void]$menu.Items.Add($sendClip)
    [void]$menu.Items.Add('-')
    $ui = $menu.Items.Add('Open send window')
    $ui.add_Click({ Start-Qd @('ui') 'window' })
    $folder = $menu.Items.Add('Open received folder')
    $folder.add_Click({ New-Item -ItemType Directory -Force $Received | Out-Null; Start-Process explorer.exe $Received })
    [void]$menu.Items.Add('-')
    $quit = $menu.Items.Add('Exit')
    $quit.add_Click({ $tray.Visible = $false; [System.Windows.Forms.Application]::Exit() })
}
$menu.add_Opening({ Build-Menu })
Build-Menu
$tray.add_DoubleClick({ Start-Qd @('ui') 'window' })

# Tell the person how each send went.
$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 1000
$timer.add_Tick({
    foreach ($job in @($running)) {
        if ($job.Proc.HasExited -and $job.What -ne 'window') {
            if ($job.Proc.ExitCode -eq 0) { $tray.ShowBalloonTip(3000, 'QuicDrop', "Sent $($job.What)", 'Info') }
            else { $tray.ShowBalloonTip(5000, 'QuicDrop', "Could not send $($job.What) (is the device on?)", 'Warning') }
        }
        if ($job.Proc.HasExited) { $running.Remove($job) }
    }
})
$timer.Start()

[System.Windows.Forms.Application]::Run()
$tray.Dispose()
