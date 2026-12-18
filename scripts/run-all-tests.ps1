# Runs every test, including the slow ones that touch the real machine, and writes a summary.
# Quit MediaCompact first (the end-to-end tests drive the single-instance tray app).
#   powershell -File scripts\run-all-tests.ps1 [-TargetDir C:\short\path] [-Out test-run.txt]
#
# What the "ignored" tests do to your machine (all restore what they changed):
#   * clipboard tests: overwrite the clipboard (text is saved and restored; an image is not)
#   * hotkey test: sends Ctrl+Alt+Shift+C to the desktop
#   * start-with-Windows test: temporarily writes HKCU\...\Run\MediaCompact (skipped if present)
#   * burst test: creates 1,003 small files under %TEMP% (run in release mode)
param([string]$TargetDir = "", [string]$Out = "test-run.txt")
$ErrorActionPreference = "Continue"
if ($TargetDir) { $env:CARGO_TARGET_DIR = $TargetDir }
Get-Process mediacompact* -ErrorAction SilentlyContinue | Stop-Process -Force
function Run($title, [scriptblock]$cmd) {
    "=== $title" | Tee-Object -FilePath $Out -Append
    & $cmd 2>&1 | Select-String -Pattern "^error|warning:|test result|FAILED|panicked|^test .* (ok|FAILED|ignored)|burst finished|files written|clipboard formats|pipe DACL|working set:" | ForEach-Object { $_.ToString() } | Tee-Object -FilePath $Out -Append
}
Remove-Item $Out -ErrorAction SilentlyContinue
"started $(Get-Date -Format o)" | Tee-Object -FilePath $Out -Append
Run "cargo fmt --check" { cargo fmt --check; if ($LASTEXITCODE -eq 0) { "fmt clean" } }
Run "cargo clippy" { cargo clippy --all-targets --locked -- -D warnings; if ($LASTEXITCODE -eq 0) { "clippy clean" } }
Run "all non-ignored tests (debug)" { cargo test --locked -- --test-threads=1 }
Run "ignored: clipboard, hotkey, registry (debug)" { cargo test --locked --test e2e -- clipboard_images png_clipboard start_with_windows --ignored --test-threads=1 --nocapture }
Run "ignored: 1,003-file burst (release)" { cargo test --release --locked --test e2e a_burst -- --ignored --test-threads=1 --nocapture }
"finished $(Get-Date -Format o)" | Tee-Object -FilePath $Out -Append
