# Non-interactive screenshot of the running PixaCast window: no clicks, no focus change, no cursor move.
#   powershell -File shot-quiet.ps1 -Out C:\tmp\pixacast.png [-Class PixaCastMainWindow]
# PrintWindow(PW_RENDERFULLCONTENT) renders the window even when it is behind others (WebView2 included on
# Windows 11); if that comes back blank, falls back to CopyFromScreen of the DWM frame bounds.
# Also prints whether the user is at the PC (GetLastInputInfo idle seconds + foreground window).
param([Parameter(Mandatory)] [string]$Out, [string]$Class = "PixaCastMainWindow")
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices; using System.Text;
public class QShot {
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowW(string c, IntPtr t);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint f);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool GetLastInputInfo(ref LASTINPUTINFO p);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr h, int a, out RECT r, int s);
  public struct RECT { public int L, T, R, B; }
  public struct LASTINPUTINFO { public uint cbSize; public uint dwTime; }
  public static double IdleSeconds() { var i = new LASTINPUTINFO(); i.cbSize = 8; GetLastInputInfo(ref i); return ((uint)Environment.TickCount - i.dwTime) / 1000.0; }
}
"@
[QShot]::SetProcessDPIAware() | Out-Null
$h = [QShot]::FindWindowW($Class, [IntPtr]::Zero)
"idle_seconds={0:N0} foreground_is_pixacast={1}" -f [QShot]::IdleSeconds(), ([QShot]::GetForegroundWindow() -eq $h)
if ($h -eq [IntPtr]::Zero) { "no window of class $Class"; exit 1 }
$wr = New-Object QShot+RECT; [QShot]::GetWindowRect($h, [ref]$wr) | Out-Null
$fr = New-Object QShot+RECT; [QShot]::DwmGetWindowAttribute($h, 9, [ref]$fr, 16) | Out-Null
$W = $wr.R - $wr.L; $H = $wr.B - $wr.T
$bmp = New-Object Drawing.Bitmap $W, $H
$g = [Drawing.Graphics]::FromImage($bmp)
$hdc = $g.GetHdc()
$ok = [QShot]::PrintWindow($h, $hdc, 2)
$g.ReleaseHdc($hdc); $g.Dispose()
# Crop the invisible resize borders: keep the DWM frame bounds.
$cx = $fr.L - $wr.L; $cy = $fr.T - $wr.T; $cw = $fr.R - $fr.L; $ch = $fr.B - $fr.T
$crop = $bmp.Clone((New-Object Drawing.Rectangle $cx, $cy, $cw, $ch), $bmp.PixelFormat)
# Blank check: sample a grid of pixels.
$distinct = @{}
for ($x = 5; $x -lt $cw; $x += [Math]::Max(1, [int]($cw / 23))) { for ($y = 5; $y -lt $ch; $y += [Math]::Max(1, [int]($ch / 31))) { $distinct[$crop.GetPixel($x, $y).ToArgb()] = 1 } }
if (-not $ok -or $distinct.Count -lt 4) {
  "PrintWindow blank ($($distinct.Count) colours); using CopyFromScreen"
  $crop.Dispose()
  $crop = New-Object Drawing.Bitmap $cw, $ch
  $g2 = [Drawing.Graphics]::FromImage($crop)
  $g2.CopyFromScreen($fr.L, $fr.T, 0, 0, (New-Object Drawing.Size $cw, $ch))
  $g2.Dispose()
}
$crop.Save($Out, [Drawing.Imaging.ImageFormat]::Png)
"saved $Out ${cw}x${ch} via $(if ($ok -and $distinct.Count -ge 4) { 'PrintWindow' } else { 'CopyFromScreen' })"
