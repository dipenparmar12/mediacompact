# Format check, lint, test and release build (the CI sequence). Run from the repository root:
#   powershell -File scripts\build.ps1
# If the linker fails with LNK1104 because the checkout path is very long, pass a short target dir:
#   powershell -File scripts\build.ps1 -TargetDir C:\mc-target
param([string]$TargetDir = "")
$ErrorActionPreference = "Stop"
if ($TargetDir) { $env:CARGO_TARGET_DIR = $TargetDir }
function Step($name, [scriptblock]$cmd) {
    Write-Host "== $name" -ForegroundColor Cyan
    & $cmd
    if ($LASTEXITCODE -ne 0) { throw "$name failed (exit $LASTEXITCODE)" }
}
Step "cargo fmt --check" { cargo fmt --check }
Step "cargo clippy" { cargo clippy --all-targets --locked -- -D warnings }
# End-to-end tests drive the real tray app (single instance per user): make sure none is running.
Step "cargo test" { cargo test --locked -- --test-threads=1 }
Step "cargo build --release --locked" { cargo build --release --locked }
Write-Host "Release binaries are in $(if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' })\release"
Write-Host "Slow or clipboard-touching tests: cargo test --release --test e2e -- --ignored --test-threads=1"
