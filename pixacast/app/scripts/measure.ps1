# Launch PixaCast once (no clicks), record its startup timeline and its idle CPU / memory.
#   powershell -File measure.ps1 -Exe C:\pxbuild\pixacast-app\release\pixacast-app.exe [-Settle 15] [-Sample 30]
# Startup: PIXACAST_PERF timeline (ms since main; first line = loader time, negative).
# Idle: CPU seconds used by the app + its WebView2 processes (matched by the identifier in their command line)
# over -Sample seconds after -Settle seconds, and their summed working set / private bytes at the end.
param([Parameter(Mandatory)] [string]$Exe, [int]$Settle = 15, [int]$Sample = 30, [string]$Log = "$env:TEMP\pixacast-perf.log")
$ident = "com.pixaos.pixacast"
Remove-Item $Log -ErrorAction SilentlyContinue
$env:PIXACAST_PERF = $Log
$p = Start-Process $Exe -PassThru
Remove-Item Env:\PIXACAST_PERF
Start-Sleep -Seconds $Settle
function Get-Tree {
  $procs = @(Get-CimInstance Win32_Process -Filter "ProcessId=$($p.Id)")
  $procs += @(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" | Where-Object { $_.CommandLine -like "*$ident*" })
  $procs
}
function Cpu100ns($t) { ($t | Measure-Object -Property KernelModeTime -Sum).Sum + ($t | Measure-Object -Property UserModeTime -Sum).Sum }
$t0 = Get-Tree; $c0 = Cpu100ns $t0
Start-Sleep -Seconds $Sample
$t1 = Get-Tree; $c1 = Cpu100ns $t1
$cpuS = ($c1 - $c0) / 1e7
$ws = ($t1 | Measure-Object -Property WorkingSetSize -Sum).Sum / 1MB
$priv = ($t1 | Measure-Object -Property PrivatePageCount -Sum).Sum / 1MB
$app = $t1 | Where-Object { $_.ProcessId -eq $p.Id }
"processes: $($t1.Count) (app + WebView2)"
"idle CPU over $Sample s: {0:N2} s total = {1:N2} % of one core" -f $cpuS, (100 * $cpuS / $Sample)
"working set: {0:N0} MB total (app alone {1:N0} MB); private: {2:N0} MB" -f $ws, ($app.WorkingSetSize / 1MB), $priv
"--- startup timeline (ms since main) ---"
Get-Content $Log
"pid=$($p.Id)"
