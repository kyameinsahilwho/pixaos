param([string]$Out, [int]$N = 6)
Add-Type -AssemblyName System.Windows.Forms
$f = New-Object System.Windows.Forms.Form
$f.Text = 'pxc-flash'; $f.StartPosition = 'Manual'; $f.Location = New-Object System.Drawing.Point(60,60)
$f.Size = New-Object System.Drawing.Size(900,650); $f.BackColor = [System.Drawing.Color]::Black; $f.TopMost = $true
$f.Show(); [System.Windows.Forms.Application]::DoEvents()
$log = New-Object System.Collections.Generic.List[string]
$sw = [System.Diagnostics.Stopwatch]
Start-Sleep -Milliseconds 3000
for ($i = 0; $i -lt $N; $i++) {
  $f.BackColor = [System.Drawing.Color]::White; $f.Refresh(); $t = $sw::GetTimestamp(); $log.Add("white $t")
  $end = (Get-Date).AddMilliseconds(1000); while ((Get-Date) -lt $end) { [System.Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 5 }
  $f.BackColor = [System.Drawing.Color]::Black; $f.Refresh(); $t = $sw::GetTimestamp(); $log.Add("black $t")
  $end = (Get-Date).AddMilliseconds(1500); while ((Get-Date) -lt $end) { [System.Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 5 }
}
$f.Close()
$log | Set-Content -Path $Out -Encoding ascii
