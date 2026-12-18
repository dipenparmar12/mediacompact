# Throughput and peak-memory benchmark on synthetic images (no real photos or screenshots are used).
# Usage: powershell -File benchmarks\run-throughput.ps1 -Bench <path to bench.exe> -Out <results.json>
param(
    [Parameter(Mandatory)] [string]$Bench,
    [Parameter(Mandatory)] [string]$Out,
    [string]$Work = "$env:TEMP\mediacompact-bench-images"
)
Add-Type -AssemblyName System.Drawing
Remove-Item $Work -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory $Work | Out-Null
$png = [System.Drawing.Imaging.ImageFormat]::Png
$rng = New-Object System.Random 42

function New-Canvas($w, $h, $color) {
    $b = New-Object System.Drawing.Bitmap $w, $h, ([System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $g = [System.Drawing.Graphics]::FromImage($b); $g.Clear($color)
    return @($b, $g)
}

# 1. text: a code editor full of text
$b, $g = New-Canvas 1920 1080 ([System.Drawing.Color]::FromArgb(30, 30, 36))
$f = New-Object System.Drawing.Font("Consolas", 13)
$g.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::ClearTypeGridFit
for ($i = 0; $i -lt 48; $i++) { $g.DrawString(("{0:D3}  function render(items, options) {{ return items.filter(x => x.visible).map(x => x.value * $i) }}" -f $i), $f, [System.Drawing.Brushes]::LightGray, 20, 8 + $i * 22) }
$g.Dispose(); $b.Save("$Work\text-1080p.png", $png); $b.Dispose()

# 2. ui: flat panels, borders, gradients, a few icons
$b, $g = New-Canvas 1920 1080 ([System.Drawing.Color]::FromArgb(243, 244, 246))
$g.FillRectangle([System.Drawing.Brushes]::White, 240, 0, 1680, 1080)
$g.FillRectangle((New-Object System.Drawing.Drawing2D.LinearGradientBrush((New-Object System.Drawing.Rectangle 0, 0, 240, 1080), [System.Drawing.Color]::FromArgb(40, 60, 120), [System.Drawing.Color]::FromArgb(20, 30, 60), 90.0)), 0, 0, 240, 1080)
for ($r = 0; $r -lt 8; $r++) { for ($c = 0; $c -lt 4; $c++) {
    $g.FillRectangle([System.Drawing.Brushes]::WhiteSmoke, 280 + $c * 400, 80 + $r * 120, 380, 100)
    $g.DrawRectangle([System.Drawing.Pens]::LightGray, 280 + $c * 400, 80 + $r * 120, 380, 100)
    $g.FillEllipse([System.Drawing.Brushes]::SteelBlue, 296 + $c * 400, 100 + $r * 120, 40, 40)
    $g.DrawString("Item $r.$c", (New-Object System.Drawing.Font("Segoe UI", 12)), [System.Drawing.Brushes]::Black, 350 + $c * 400, 104 + $r * 120)
} }
$g.Dispose(); $b.Save("$Work\ui-1080p.png", $png); $b.Dispose()

# 3. photo-like: smooth blobs upscaled, plus fine noise (synthetic, not a real photograph)
$small = New-Object System.Drawing.Bitmap 240, 135, ([System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
$sg = [System.Drawing.Graphics]::FromImage($small); $sg.Clear([System.Drawing.Color]::FromArgb(90, 120, 160)); $sg.SmoothingMode = 'AntiAlias'
for ($i = 0; $i -lt 70; $i++) { $col = [System.Drawing.Color]::FromArgb(140, $rng.Next(256), $rng.Next(256), $rng.Next(256)); $br = New-Object System.Drawing.SolidBrush $col; $sg.FillEllipse($br, $rng.Next(-40, 220), $rng.Next(-30, 120), $rng.Next(30, 140), $rng.Next(30, 100)) }
$sg.Dispose()
function New-Photo($w, $h) {
    $p = New-Object System.Drawing.Bitmap $w, $h, ([System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $pg = [System.Drawing.Graphics]::FromImage($p); $pg.InterpolationMode = 'HighQualityBicubic'; $pg.DrawImage($small, 0, 0, $w, $h)
    $rect = New-Object System.Drawing.Rectangle 0, 0, $w, $h
    $n = New-Object System.Drawing.Bitmap $w, $h, ([System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $d = $n.LockBits($rect, 'WriteOnly', $n.PixelFormat); $buf = New-Object byte[] ($d.Stride * $h); $rng.NextBytes($buf)
    [System.Runtime.InteropServices.Marshal]::Copy($buf, 0, $d.Scan0, $buf.Length); $n.UnlockBits($d)
    $cm = New-Object System.Drawing.Imaging.ColorMatrix; $cm.Matrix33 = 0.05
    $ia = New-Object System.Drawing.Imaging.ImageAttributes; $ia.SetColorMatrix($cm)
    $pg.DrawImage($n, $rect, 0, 0, $w, $h, [System.Drawing.GraphicsUnit]::Pixel, $ia)
    $pg.Dispose(); $n.Dispose()
    return $p
}
$p = New-Photo 1920 1080; $p.Save("$Work\photo-1080p.png", $png)
$jpg = [System.Drawing.Imaging.ImageCodecInfo]::GetImageEncoders() | Where-Object MimeType -eq 'image/jpeg'
$ep = New-Object System.Drawing.Imaging.EncoderParameters 1; $ep.Param[0] = New-Object System.Drawing.Imaging.EncoderParameter([System.Drawing.Imaging.Encoder]::Quality, [long]90)
$p.Save("$Work\photo-1080p.jpg", $jpg, $ep); $p.Dispose()
$p = New-Photo 3840 2160; $p.Save("$Work\photo-4k.png", $png); $p.Dispose()
$b, $g = New-Canvas 3840 2160 ([System.Drawing.Color]::FromArgb(30, 30, 36)); $g.Dispose(); $b.Save("$Work\flat-4k.png", $png); $b.Dispose()

$results = @()
foreach ($effort in @("eco", "balanced")) {
    foreach ($f in @("text-1080p.png", "ui-1080p.png", "photo-1080p.png", "photo-1080p.jpg", "photo-4k.png", "flat-4k.png")) {
        $r = & $Bench "$Work\$f" $effort | ConvertFrom-Json; $r | Add-Member effort $effort; $results += $r
    }
}
# Strongest lossless (zopfli) and reduced-quality levels on the same images
foreach ($f in @("text-1080p.png", "ui-1080p.png", "photo-1080p.png", "photo-1080p.jpg")) {
    $r = & $Bench "$Work\$f" maximum smallest - | ConvertFrom-Json; $r | Add-Member effort maximum; $results += $r
}
foreach ($pct in @(10, 25, 50)) {
    foreach ($f in @("text-1080p.png", "ui-1080p.png", "photo-1080p.png", "photo-1080p.jpg", "photo-4k.png")) {
        $r = & $Bench "$Work\$f" balanced smallest - reduced $pct | ConvertFrom-Json
        $r | Add-Member effort "reduced-$pct%"; $results += $r
    }
}
# "already optimized": the optimizer's own output goes back in and should be left alone
foreach ($f in @("text-1080p.png", "ui-1080p.png", "photo-1080p.jpg")) {
    $once = "$Work\once-$f"
    $null = & $Bench "$Work\$f" balanced smallest $once
    $r = & $Bench $once balanced | ConvertFrom-Json; $r.file = "already-optimized-$f"; $r | Add-Member effort balanced; $results += $r
}
$results | ConvertTo-Json | Set-Content $Out -Encoding utf8
$results | Format-Table file, effort, status, format, in, out, psnr, ms, peak_ws_mb -AutoSize
