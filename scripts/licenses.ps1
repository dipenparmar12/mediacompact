# Regenerates THIRD_PARTY_LICENSES.md from the locked dependency tree (normal dependencies of
# the shipped programs). Run from the repository root: powershell -File scripts\licenses.ps1
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
$lines = cargo tree --locked -e normal --prefix none --format "{p}|{l}|{r}" | Sort-Object -Unique
$rows = foreach ($l in $lines) {
    $parts = $l -split "\|", 3
    if ($parts[0] -match "^mediacompact ") { continue }
    $name = ($parts[0] -replace " \(\*\)$", "" -replace " \(proc-macro\)$", "").Trim()
    $repo = ($parts[2] -replace " \(\*\)$", "").Trim()
    "| $name | $($parts[1].Trim()) | $repo |"
}
$rows = $rows | Sort-Object -Unique
$md = @"
# Third-party licenses

MediaCompact is released under the MIT license (see LICENSE). It statically links the Rust crates
below. The table is generated from ``Cargo.lock`` by ``scripts/licenses.ps1``; each crate's license
text is in its own repository and in the crate archive downloaded by Cargo.

Native code compiled into the program:

- **libjpeg / MozJPEG** (via ``mozjpeg-sys``): IJG, BSD-3-Clause and Zlib licenses.
- **libwebp** (via ``libwebp-sys``): BSD-3-Clause.
- **libdeflate** (via ``libdeflate-sys``, used by oxipng): MIT.
- **BLAKE3** (Rust implementation with C SIMD kernels): CC0-1.0 OR Apache-2.0.

No third-party code is downloaded at run time. Several licenses (MIT, BSD, Apache-2.0, IJG) require
that this notice accompany binary distributions; it ships with every release.

| Crate | License (SPDX) | Repository |
|---|---|---|
$($rows -join "`n")
"@
Set-Content -Path (Join-Path $root "THIRD_PARTY_LICENSES.md") -Value $md -Encoding utf8
Write-Host "wrote THIRD_PARTY_LICENSES.md ($($rows.Count) crates)"
