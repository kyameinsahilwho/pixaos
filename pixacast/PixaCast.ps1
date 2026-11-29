# PixaCast one-click: hotspot on -> find the projector -> cast the screen at clean 720p.
# Usage: right-click > Run with PowerShell, or: powershell -ExecutionPolicy Bypass -File PixaCast.ps1 [-Fps 60] [-Hevc] [-Bitrate 10] [-To <projector-ip>]
# -To (or the PIXACAST_TO environment variable) is tried first; otherwise the hotspot's ARP table is scanned.
param([int]$Fps = 30, [switch]$Hevc, [double]$Bitrate = 8, [string]$To = $env:PIXACAST_TO)
$ErrorActionPreference = 'Stop'
$exe = Join-Path $PSScriptRoot 'sender\target\release\pixacast.exe'

# 1. Laptop Mobile Hotspot on (shares the current Wi-Fi; laptop stays online)
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTask = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0]
[void][Windows.Networking.Connectivity.NetworkInformation, Windows.Networking.Connectivity, ContentType = WindowsRuntime]
[void][Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager, Windows.Networking.NetworkOperators, ContentType = WindowsRuntime]
$p = [Windows.Networking.Connectivity.NetworkInformation]::GetInternetConnectionProfile()
$tm = [Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager]::CreateFromConnectionProfile($p)
if ($tm.TetheringOperationalState -ne 'On') {
    Write-Host 'Turning on the laptop hotspot...'
    $t = $asTask.MakeGenericMethod([Windows.Networking.NetworkOperators.NetworkOperatorTetheringOperationResult]).Invoke($null, @($tm.StartTetheringAsync()))
    $t.Wait(-1) | Out-Null
}

# 2. Find the projector: PixaCast receiver listens on TCP 47800 on the hotspot subnet
Write-Host 'Looking for the PixaPlay...'
$target = $null
for ($i = 0; $i -lt 60 -and -not $target; $i++) {
    $first = @(); if ($To) { $first = @($To) }
    $cands = $first + (arp -a | Select-String '192\.168\.137\.(\d+)' -AllMatches | ForEach-Object { $_.Matches.Value }) | Select-Object -Unique
    foreach ($ip in $cands) {
        if ($ip -match '\.(1|255)$') { continue }
        $c = New-Object Net.Sockets.TcpClient
        try { if ($c.ConnectAsync($ip, 47800).Wait(400) -and $c.Connected) { $target = $ip } } catch {} finally { $c.Close() }
        if ($target) { break }
    }
    if (-not $target) { Start-Sleep 2 }
}
if (-not $target) { Write-Host 'PixaPlay not found. Is it on and connected to the laptop hotspot?'; Read-Host 'Enter to close'; exit 1 }

# 3. Cast (Ctrl+C or BACK on the remote to stop)
Write-Host "Casting to $target  (Ctrl+C here, or BACK on the remote, to stop)"
$a = @('--to', $target, '--fps', $Fps, '--bitrate', $Bitrate, '--stats')
if ($Hevc) { $a += '--hevc' }
& $exe @a
