# Builds the release programs and the installer, and assembles releases\:
#   MediaCompact-x64.exe          tray app (portable)
#   mediacompact.exe              command-line tool
#   MediaCompact-Setup-x64.exe    per-user installer (embeds both programs)
#   MediaCompact-portable-x64.zip tray app + CLI + portable.txt + docs
#   SHA256SUMS.txt
# Usage (repository root): powershell -File scripts\package.ps1 [-TargetDir C:\short\path]
param([string]$TargetDir = "$env:LOCALAPPDATA\Temp\mediacompact-target")
$ErrorActionPreference = "Stop"
$env:CARGO_TARGET_DIR = $TargetDir
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
cargo build --release --locked
if ($LASTEXITCODE -ne 0) { throw "release build failed" }
$rel = Join-Path $TargetDir "release"
$env:MC_TRAY_EXE = Join-Path $rel "mediacompact-tray.exe"
$env:MC_CLI_EXE = Join-Path $rel "mediacompact.exe"
cargo build --release --locked --manifest-path installer\Cargo.toml --target-dir (Join-Path $TargetDir "installer")
if ($LASTEXITCODE -ne 0) { throw "installer build failed" }

$out = Join-Path $root "releases"
Remove-Item $out -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $out | Out-Null
Copy-Item $env:MC_TRAY_EXE (Join-Path $out "MediaCompact-x64.exe")
Copy-Item $env:MC_CLI_EXE (Join-Path $out "mediacompact.exe")
Copy-Item (Join-Path $TargetDir "installer\release\mediacompact-setup.exe") (Join-Path $out "MediaCompact-Setup-x64.exe")

# Portable bundle: portable.txt next to the exe keeps all data in .\data
$stage = Join-Path $env:TEMP "mediacompact-portable-stage"
Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item $env:MC_TRAY_EXE (Join-Path $stage "mediacompact-tray.exe")
Copy-Item $env:MC_CLI_EXE (Join-Path $stage "mediacompact.exe")
Set-Content (Join-Path $stage "portable.txt") "Portable mode: settings, history, cache and logs are kept in the 'data' folder next to this file. Delete this file to use %LOCALAPPDATA%\MediaCompact instead."
foreach ($f in "README.md", "LICENSE", "THIRD_PARTY_LICENSES.md") { Copy-Item (Join-Path $root $f) $stage }
Compress-Archive -Path (Join-Path $stage "*") -DestinationPath (Join-Path $out "MediaCompact-portable-x64.zip")
Remove-Item $stage -Recurse -Force

Get-ChildItem $out -File | Where-Object Name -ne "SHA256SUMS.txt" | ForEach-Object {
    $h = (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower()
    "$h *$($_.Name)"
} | Set-Content (Join-Path $out "SHA256SUMS.txt") -Encoding ascii
Get-ChildItem $out -File | Select-Object Name, @{n = "KB"; e = { [int]($_.Length / 1KB) } }
Get-Content (Join-Path $out "SHA256SUMS.txt")
