<#
.SYNOPSIS
  Add (or remove) "QuicDrop" in the Windows 11 right-click menu: a submenu with one entry per paired device
  and "Get a link". Without it the same entries are still in "Show more options -> Send to".
.DESCRIPTION
  Windows 11's new context menu only lists verbs that a *package* declares, so this registers a small
  "sparse" package that points at quicdrop_shell.dll (built from crates/shellext) next to qd.exe.
  The package is signed with a certificate made here and trusted on this PC only (that is the one step
  that needs administrator rights; the script asks for it by itself).

      cargo build --release -p quicdrop -p quicdrop-shell
      .\packaging\windows\shellmenu.ps1             # install or upgrade
      .\packaging\windows\shellmenu.ps1 -Remove     # take it out again, certificate included
#>
param([switch]$Remove)
$ErrorActionPreference = 'Stop'

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    $relaunch = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$PSCommandPath`"") + $(if ($Remove) { '-Remove' })
    Start-Process powershell -Verb RunAs -Wait -ArgumentList $relaunch
    Get-Content (Join-Path $env:TEMP 'quicdrop-menu.log') -ErrorAction SilentlyContinue
    return
}
Start-Transcript -Path (Join-Path $env:TEMP 'quicdrop-menu.log') -Force | Out-Null

$repo = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$bin = Join-Path $env:LOCALAPPDATA 'quicdrop\bin'
$pkgName = 'QuicDrop.ContextMenu'
$subject = 'CN=QuicDrop'
$clsid = '69E739CC-D4C2-4D41-AA75-CE795D340714'   # the same one as in crates/shellext/src/lib.rs
$msix = Join-Path $env:LOCALAPPDATA 'quicdrop\quicdrop-menu.msix'

function Remove-Menu {
    Get-AppxPackage -Name $pkgName | Remove-AppxPackage
    Get-ChildItem Cert:\LocalMachine\TrustedPeople | Where-Object { $_.Subject -eq $subject } | Remove-Item
    Get-ChildItem Cert:\CurrentUser\My | Where-Object { $_.Subject -eq $subject } | Remove-Item
    Remove-Item $msix -Force -ErrorAction SilentlyContinue
}

if ($Remove) {
    Remove-Menu
    Write-Host 'Removed the QuicDrop entry from the right-click menu.'
    return
}

$dll = Join-Path $repo 'target\release\quicdrop_shell.dll'
if (-not (Test-Path $dll)) { throw "Build first: cargo build --release -p quicdrop-shell  (missing $dll)" }
if (-not (Test-Path (Join-Path $bin 'qd.exe'))) { throw "Install QuicDrop first (packaging\windows\install.ps1): $bin\qd.exe is missing" }
$kits = Get-ChildItem 'C:\Program Files (x86)\Windows Kits\10\bin' -Directory | Where-Object { Test-Path (Join-Path $_.FullName 'x64\makeappx.exe') } | Sort-Object Name | Select-Object -Last 1
if (-not $kits) { throw 'The Windows SDK (makeappx.exe, signtool.exe) is needed to build the package: install the "Windows SDK" component.' }
$makeappx = Join-Path $kits.FullName 'x64\makeappx.exe'
$signtool = Join-Path $kits.FullName 'x64\signtool.exe'

# An explorer window can have the old DLL loaded: the package must go before the file is replaced.
Get-AppxPackage -Name $pkgName | Remove-AppxPackage
Get-Process dllhost -ErrorAction SilentlyContinue | Where-Object { try { $_.Modules.ModuleName -contains 'quicdrop_shell.dll' } catch { $false } } | Stop-Process -Force
Copy-Item $dll (Join-Path $bin 'quicdrop_shell.dll') -Force

Add-Type -AssemblyName System.Drawing
$icon = Join-Path $repo 'android\app\src\main\res\mipmap-xxxhdpi\ic_launcher.png'
$stage = Join-Path $env:TEMP 'quicdrop-menu-pkg'
Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force (Join-Path $stage 'Assets') | Out-Null

# The menu icon: the app icon as a PNG-in-ICO file (qd.exe has no icon resource).
$png = [IO.File]::ReadAllBytes($icon)
$ico = New-Object IO.MemoryStream
$w = New-Object IO.BinaryWriter $ico
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]1)
$w.Write([byte]192); $w.Write([byte]192); $w.Write([byte]0); $w.Write([byte]0); $w.Write([uint16]1); $w.Write([uint16]32)
$w.Write([uint32]$png.Length); $w.Write([uint32]22); $w.Write($png); $w.Flush()
[IO.File]::WriteAllBytes((Join-Path $bin 'quicdrop.ico'), $ico.ToArray())

# The package's own logos.
$src = [System.Drawing.Image]::FromFile($icon)
foreach ($l in @(@('Square44x44Logo.png', 44), @('Square150x150Logo.png', 150), @('StoreLogo.png', 50))) {
    $bmp = New-Object System.Drawing.Bitmap $l[1], $l[1]
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.InterpolationMode = 'HighQualityBicubic'; $g.DrawImage($src, 0, 0, $l[1], $l[1]); $g.Dispose()
    $bmp.Save((Join-Path $stage "Assets\$($l[0])"), [System.Drawing.Imaging.ImageFormat]::Png); $bmp.Dispose()
}
$src.Dispose()

@"
<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
         xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
         xmlns:uap10="http://schemas.microsoft.com/appx/manifest/uap/windows10/10"
         xmlns:desktop4="http://schemas.microsoft.com/appx/manifest/desktop/windows10/4"
         xmlns:desktop5="http://schemas.microsoft.com/appx/manifest/desktop/windows10/5"
         xmlns:com="http://schemas.microsoft.com/appx/manifest/com/windows10"
         xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
         IgnorableNamespaces="uap uap10 desktop4 desktop5 com rescap">
  <Identity Name="$pkgName" Publisher="$subject" Version="1.0.0.0" ProcessorArchitecture="x64" />
  <Properties>
    <DisplayName>QuicDrop</DisplayName>
    <PublisherDisplayName>QuicDrop</PublisherDisplayName>
    <Logo>Assets\StoreLogo.png</Logo>
    <uap10:AllowExternalContent>true</uap10:AllowExternalContent>
  </Properties>
  <Resources><Resource Language="en-us" /></Resources>
  <Dependencies>
    <TargetDeviceFamily Name="Windows.Desktop" MinVersion="10.0.19041.0" MaxVersionTested="10.0.26100.0" />
  </Dependencies>
  <Capabilities>
    <rescap:Capability Name="runFullTrust" />
    <rescap:Capability Name="unvirtualizedResources" />
  </Capabilities>
  <Applications>
    <Application Id="QuicDrop" Executable="qd.exe" uap10:TrustLevel="mediumIL" uap10:RuntimeBehavior="win32App">
      <uap:VisualElements AppListEntry="none" DisplayName="QuicDrop" Description="Send files with QuicDrop" BackgroundColor="transparent"
                          Square150x150Logo="Assets\Square150x150Logo.png" Square44x44Logo="Assets\Square44x44Logo.png" />
      <Extensions>
        <desktop4:Extension Category="windows.fileExplorerContextMenus">
          <desktop4:FileExplorerContextMenus>
            <desktop5:ItemType Type="*"><desktop5:Verb Id="QuicDrop" Clsid="$clsid" /></desktop5:ItemType>
            <desktop5:ItemType Type="Directory"><desktop5:Verb Id="QuicDrop" Clsid="$clsid" /></desktop5:ItemType>
          </desktop4:FileExplorerContextMenus>
        </desktop4:Extension>
        <com:Extension Category="windows.comServer">
          <com:ComServer>
            <com:SurrogateServer DisplayName="QuicDrop context menu">
              <com:Class Id="$clsid" Path="quicdrop_shell.dll" ThreadingModel="STA" />
            </com:SurrogateServer>
          </com:ComServer>
        </com:Extension>
      </Extensions>
    </Application>
  </Applications>
</Package>
"@ | Set-Content (Join-Path $stage 'AppxManifest.xml') -Encoding UTF8

# A certificate for this PC only: the package must be signed, and Windows must trust whoever signed it.
$cert = Get-ChildItem Cert:\CurrentUser\My | Where-Object { $_.Subject -eq $subject -and $_.NotAfter -gt (Get-Date).AddDays(30) } | Select-Object -First 1
if (-not $cert) {
    $cert = New-SelfSignedCertificate -Type Custom -Subject $subject -KeyUsage DigitalSignature -FriendlyName 'QuicDrop context menu' `
        -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddYears(10) `
        -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
}
$cer = Join-Path $env:TEMP 'quicdrop-menu.cer'
Export-Certificate -Cert $cert -FilePath $cer | Out-Null
Import-Certificate -FilePath $cer -CertStoreLocation Cert:\LocalMachine\TrustedPeople | Out-Null

Remove-Item $msix -Force -ErrorAction SilentlyContinue
& $makeappx pack /d $stage /p $msix /nv /o | Out-Host
if ($LASTEXITCODE) { throw 'makeappx failed' }
& $signtool sign /fd SHA256 /sha1 $cert.Thumbprint /s My $msix | Out-Host
if ($LASTEXITCODE) { throw 'signtool failed' }
Add-AppxPackage -Path $msix -ExternalLocation $bin
Write-Host 'Done: right-click a file or folder -> QuicDrop. (If it does not show up yet, sign out and back in, or restart Explorer.)'
