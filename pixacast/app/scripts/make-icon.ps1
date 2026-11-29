# Draws the 1024x1024 PixaCast mark (a projector lens throwing a beam onto a screen) to src-tauri/icons/source.png.
# Then: cd src-tauri; npx -y @tauri-apps/cli@2 icon icons/source.png -o icons
Add-Type -AssemblyName System.Drawing
$out = Join-Path $PSScriptRoot '..\src-tauri\icons\source.png'
$S = 1024
$bmp = New-Object Drawing.Bitmap $S, $S, ([Drawing.Imaging.PixelFormat]::Format32bppArgb)
$g = [Drawing.Graphics]::FromImage($bmp)
$g.SmoothingMode = 'AntiAlias'
$g.Clear([Drawing.Color]::Transparent)

function RoundRect([float]$x, [float]$y, [float]$w, [float]$h, [float]$r) {
    $p = New-Object Drawing.Drawing2D.GraphicsPath
    $d = $r * 2
    $p.AddArc($x, $y, $d, $d, 180, 90)
    $p.AddArc(($x + $w - $d), $y, $d, $d, 270, 90)
    $p.AddArc(($x + $w - $d), ($y + $h - $d), $d, $d, 0, 90)
    $p.AddArc($x, ($y + $h - $d), $d, $d, 90, 90)
    $p.CloseFigure()
    return $p
}

# Tile: deep ink with a faint warm lift toward the top
$tile = RoundRect 64 64 896 896 200
$tb = New-Object Drawing.Drawing2D.LinearGradientBrush (New-Object Drawing.PointF 0, 64), (New-Object Drawing.PointF 0, 960), ([Drawing.Color]::FromArgb(255, 34, 30, 40)), ([Drawing.Color]::FromArgb(255, 15, 14, 19))
$g.FillPath($tb, $tile)

# Screen on the right (where the beam lands)
$screen = RoundRect 716 236 56 552 28
$g.FillPath((New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(255, 255, 214, 150))), $screen)

# Beam: from the lens (left) widening to the screen edges
$beam = New-Object Drawing.Drawing2D.GraphicsPath
$beam.AddPolygon([Drawing.PointF[]]@(
    (New-Object Drawing.PointF 300, 452),
    (New-Object Drawing.PointF 716, 236),
    (New-Object Drawing.PointF 716, 788),
    (New-Object Drawing.PointF 300, 572)))
$bb = New-Object Drawing.Drawing2D.LinearGradientBrush (New-Object Drawing.PointF 300, 0), (New-Object Drawing.PointF 716, 0), ([Drawing.Color]::FromArgb(235, 255, 196, 110)), ([Drawing.Color]::FromArgb(70, 255, 176, 80))
$g.FillPath($bb, $beam)

# Lens: ring + bright core
$g.FillEllipse((New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(255, 255, 150, 62))), 176, 388, 248, 248)
$g.FillEllipse((New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(255, 22, 20, 27))), 214, 426, 172, 172)
$g.FillEllipse((New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(255, 255, 236, 200))), 256, 468, 88, 88)

$g.Dispose()
$bmp.Save($out, [Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()
Write-Output "wrote $out"
