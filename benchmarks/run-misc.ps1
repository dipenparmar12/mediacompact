# Startup time, network connections, settings-window memory, combined peak memory during a large
# job, and behaviour under tight limits. Uses the release programs and the synthetic images from
# run-throughput.ps1 (run that first).
#   powershell -File benchmarks\run-misc.ps1 -Tray <MediaCompact-x64.exe> -Cli <mediacompact.exe> -Out <results.txt>
param(
    [Parameter(Mandatory)] [string]$Tray,
    [Parameter(Mandatory)] [string]$Cli,
    [Parameter(Mandatory)] [string]$Out,
    [string]$Images = "$env:TEMP\mediacompact-bench-images"
)
$ErrorActionPreference = "Continue"
Add-Type -AssemblyName System.Drawing
$root = Join-Path $env:TEMP "mediacompact-misc-bench"
Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$root\bin", "$root\data", "$root\watch" | Out-Null
Copy-Item $Tray "$root\bin\mediacompact-tray.exe"; Copy-Item $Cli "$root\bin\mediacompact.exe"
$env:MEDIACOMPACT_DATA_DIR = "$root\data"; $env:MEDIACOMPACT_NO_WIZARD = "1"
[IO.File]::WriteAllText("$root\data\config.json", (@{ folders = @(@{ path = "$root\watch" }) } | ConvertTo-Json -Depth 4))
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$pipe = "\\.\pipe\MediaCompact-$sid"
function Log($s) { $s | Tee-Object -FilePath $Out -Append }
Remove-Item $Out -ErrorAction SilentlyContinue
Log "machine: $((Get-CimInstance Win32_Processor).Name), $([int]((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory/1GB)) GB RAM, $((Get-CimInstance Win32_OperatingSystem).Caption) $((Get-CimInstance Win32_OperatingSystem).Version)"

# 1. Startup: process start until the control pipe answers (10 runs)
$times = @()
foreach ($i in 1..10) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process "$root\bin\mediacompact-tray.exe" -PassThru
    while (-not (Test-Path $pipe) -and $sw.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 5 }
    $times += $sw.ElapsedMilliseconds
    & "$root\bin\mediacompact.exe" stop | Out-Null
    $p.WaitForExit(5000) | Out-Null
}
Log ("startup to ready (ms), 10 runs: " + ($times -join ", ") + "  median=" + ($times | Sort-Object)[4] + "  max=" + ($times | Measure-Object -Maximum).Maximum)

# 2. Network: connections owned by the tray and its workers, idle and during a job
$p = Start-Process "$root\bin\mediacompact-tray.exe" -PassThru
while (-not (Test-Path $pipe)) { Start-Sleep -Milliseconds 20 }
Start-Sleep 2
$ids = @($p.Id)
$tcp = @(Get-NetTCPConnection -OwningProcess $ids -ErrorAction SilentlyContinue).Count
$udp = @(Get-NetUDPEndpoint -OwningProcess $ids -ErrorAction SilentlyContinue).Count
Log "network (idle): TCP connections/listeners=$tcp, UDP endpoints=$udp"

# 3. Memory: idle, with the settings window open, after it is closed
$p.Refresh(); $idle = $p.WorkingSet64 / 1MB
Start-Process "$root\bin\mediacompact-tray.exe" -Wait   # second launch opens settings in the running app
Start-Sleep 2; $p.Refresh(); $open = $p.WorkingSet64 / 1MB
Add-Type @"
using System; using System.Runtime.InteropServices;
public class Wm { [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string c, string t); [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l); }
"@
$h = [Wm]::FindWindow("MediaCompactSettings", $null)
if ($h -eq [IntPtr]::Zero) { $h = $p.MainWindowHandle }
[void][Wm]::PostMessage($h, 0x10, [IntPtr]::Zero, [IntPtr]::Zero)   # WM_CLOSE
Start-Sleep 2; $p.Refresh(); $closed = $p.WorkingSet64 / 1MB
Log ("tray working set MB: idle={0:N1}  settings open={1:N1}  after close={2:N1}" -f $idle, $open, $closed)

# 4. Combined peak memory (host + worker) while images are optimized through the tray.
#    ui-4k.png is a generated 3840x2160 screenshot-like image (text, panels); the others come from run-throughput.ps1.
$big = "$root\ui-4k.png"
$bmp = New-Object System.Drawing.Bitmap 3840, 2160, ([System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
$g = [System.Drawing.Graphics]::FromImage($bmp); $g.Clear([System.Drawing.Color]::FromArgb(30, 30, 36)); $font = New-Object System.Drawing.Font("Consolas", 16)
for ($i = 0; $i -lt 90; $i++) { $g.DrawString(("{0:D3}  function render(items, options) {{ return items.filter(x => x.visible).map(x => x.value * $i) }}" -f $i), $font, [System.Drawing.Brushes]::LightGray, 40, 10 + $i * 23) }
for ($r = 0; $r -lt 6; $r++) { $g.FillRectangle([System.Drawing.Brushes]::SteelBlue, 2400, 120 + $r * 300, 1300, 240) }
$g.Dispose(); $bmp.Save($big, [System.Drawing.Imaging.ImageFormat]::Png); $bmp.Dispose()
foreach ($name in @("photo-1080p.png", "ui-4k.png")) {
    $src = if ($name -eq "ui-4k.png") { $big } else { Join-Path $Images $name }
    if (-not (Test-Path $src)) { continue }
    Copy-Item $src "$root\job-$name"
    $job = Start-Job -ScriptBlock { param($cli, $f, $d) $env:MEDIACOMPACT_DATA_DIR = $d; & $cli compress $f --json } -ArgumentList "$root\bin\mediacompact.exe", "$root\job-$name", "$root\data"
    $peakSum = 0; $peakWorker = 0
    while ($job.State -eq "Running") {
        $procs = @(Get-Process mediacompact-tray -ErrorAction SilentlyContinue)
        $sum = ($procs | Measure-Object WorkingSet64 -Sum).Sum / 1MB
        if ($sum -gt $peakSum) { $peakSum = $sum }
        foreach ($q in $procs) { if ($q.Id -ne $p.Id -and $q.PeakWorkingSet64 / 1MB -gt $peakWorker) { $peakWorker = $q.PeakWorkingSet64 / 1MB } }
        Start-Sleep -Milliseconds 20
    }
    $r = Receive-Job $job | ConvertFrom-Json
    Log ("{0}: {1} {2} -> {3} bytes; peak host+worker working set (sampled) = {4:N0} MB; worker peak seen = {5:N0} MB" -f $name, $r.status, $r.original_bytes, $r.output_bytes, $peakSum, $peakWorker)
}
& "$root\bin\mediacompact.exe" stop | Out-Null; Start-Sleep 1

# 5. Tight limits through the real probes: the same image with a 64 MB budget, and an impossible RAM floor
if (Test-Path $big) {
    $env:MEDIACOMPACT_DATA_DIR = "$root\data2"
    $p4k = Join-Path $Images "photo-4k.png"
    if (Test-Path $p4k) { $o = & "$root\bin\mediacompact.exe" compress $p4k --dry-run; Log ("default 128 MB budget, 22 MB incompressible 8.3 MP photo: exit=$LASTEXITCODE  $o") }
    $c1 = "$root\tight-mem.json"; '{"resources":{"memory_mb":64},"eligibility":{"min_input_kb":0}}' | Set-Content $c1
    $o = & "$root\bin\mediacompact.exe" --config $c1 compress $big --dry-run; Log ("memory budget 64 MB: exit=$LASTEXITCODE  $o")
    $c2 = "$root\tight-ram.json"; '{"resources":{"min_free_ram_mb":60000,"suspend_free_ram_mb":0},"eligibility":{"min_input_kb":0}}' | Set-Content $c2
    $o = & "$root\bin\mediacompact.exe" --config $c2 compress $big --dry-run; Log ("RAM floor above physical RAM: exit=$LASTEXITCODE  $o")
    $c3 = "$root\tight-disk.json"; '{"resources":{"min_free_disk_mb":9000000},"eligibility":{"min_input_kb":0}}' | Set-Content $c3
    $o = & "$root\bin\mediacompact.exe" --config $c3 compress $big --dry-run; Log ("disk floor above free space: exit=$LASTEXITCODE  $o")
}
Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
