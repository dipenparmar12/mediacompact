# Idle resource benchmark for the tray app: samples working set, private bytes and CPU time
# every 30 seconds while the app watches an empty folder with clipboard monitoring on.
# Usage: powershell -File benchmarks\run-idle.ps1 -TrayExe <path> -Minutes 30 -Out <csv>
param(
    [Parameter(Mandatory)] [string]$TrayExe,
    [Parameter(Mandatory)] [string]$Out,
    [int]$Minutes = 30,
    [int]$IntervalSeconds = 30
)
$root = Join-Path $env:TEMP "mediacompact-idle-bench"
Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$root\data", "$root\watch", "$root\bin" | Out-Null
Copy-Item $TrayExe "$root\bin\mediacompact-tray.exe"
$cfg = @{ folders = @(@{ path = "$root\watch" }); clipboard = @{ enabled = $true; mode = "preserve" }; hotkeys = @{ copy_latest = "ctrl+alt+shift+c" } } | ConvertTo-Json -Depth 5
[IO.File]::WriteAllText("$root\data\config.json", $cfg)
$env:MEDIACOMPACT_DATA_DIR = "$root\data"; $env:MEDIACOMPACT_NO_WIZARD = "1"
$p = Start-Process "$root\bin\mediacompact-tray.exe" -PassThru
Start-Sleep -Seconds 5   # let startup finish
$cores = [Environment]::ProcessorCount
"minute,working_set_mb,private_mb,cpu_seconds_total,threads,handles" | Set-Content $Out
$t0 = Get-Date; $first = $null; $samples = [int]($Minutes * 60 / $IntervalSeconds)
for ($i = 0; $i -le $samples; $i++) {
    $p.Refresh()
    if ($p.HasExited) { "EXITED" | Add-Content $Out; break }
    $cpu = $p.TotalProcessorTime.TotalSeconds
    if ($null -eq $first) { $first = @{ cpu = $cpu; time = Get-Date } }
    $line = "{0:N1},{1:N1},{2:N1},{3:N3},{4},{5}" -f ((Get-Date) - $t0).TotalMinutes, ($p.WorkingSet64 / 1MB), ($p.PrivateMemorySize64 / 1MB), $cpu, $p.Threads.Count, $p.HandleCount
    $line | Add-Content $Out
    if ($i -lt $samples) { Start-Sleep -Seconds $IntervalSeconds }
}
$p.Refresh()
if (-not $p.HasExited) {
    $wall = ((Get-Date) - $first.time).TotalSeconds
    $cpuUsed = $p.TotalProcessorTime.TotalSeconds - $first.cpu
    $summary = "SUMMARY cores=$cores wall_s={0:N0} cpu_s={1:N3} avg_cpu_pct_of_one_core={2:N4} avg_cpu_pct_of_machine={3:N5} startup_ws_mb_first_sample" -f $wall, $cpuUsed, (100 * $cpuUsed / $wall), (100 * $cpuUsed / $wall / $cores)
    $summary | Add-Content $Out
    & "$env:LOCALAPPDATA\Temp\mc-t\release\mediacompact.exe" stop | Out-Null
}
Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
