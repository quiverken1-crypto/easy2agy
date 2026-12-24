$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

Write-Host "=== [1/5] Generating Google Antigravity 4-color arch icons ===" -ForegroundColor Cyan
if (Get-Command uv -ErrorAction SilentlyContinue) {
    uv run --no-project python scripts/gen_icons.py
} elseif (Get-Command python -ErrorAction SilentlyContinue) {
    python scripts/gen_icons.py
} elseif (Get-Command py -ErrorAction SilentlyContinue) {
    py -3 scripts/gen_icons.py
} else {
    throw "Python or uv not found; cannot generate icons."
}
if ($LASTEXITCODE -ne 0) { throw "gen_icons.py failed" }

Write-Host "`n=== [2/5] Running Rust unit tests ===" -ForegroundColor Cyan
cargo test --lib
if ($LASTEXITCODE -ne 0) { throw "cargo test failed" }

Write-Host "`n=== [3/5] Building release binaries (Easy2AGY / Easy2AGY-Setup / Easy2AGY-Packer) ===" -ForegroundColor Cyan
cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }

Write-Host "`n=== [4/5] Stopping old dist\ Easy2AGY processes (if any) and updating dist\ ===" -ForegroundColor Cyan
$distDir = Join-Path $PSScriptRoot "dist"
New-Item -ItemType Directory -Force -Path $distDir | Out-Null
Get-CimInstance Win32_Process | Where-Object {
    $_.ExecutablePath -and $_.ExecutablePath.StartsWith($distDir, [System.StringComparison]::OrdinalIgnoreCase) -and
    ($_.Name -in @("Easy2AGY.exe", "Easy2AGY-Setup.exe", "Easy2AGY-Packer.exe"))
} | ForEach-Object {
    Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue
}
Start-Sleep -Milliseconds 300

Copy-Item -Force "target\release\Easy2AGY.exe" (Join-Path $distDir "Easy2AGY.exe")
Copy-Item -Force "target\release\Easy2AGY-Setup.exe" (Join-Path $distDir "Easy2AGY-Setup.exe")
Copy-Item -Force "target\release\Easy2AGY-Packer.exe" (Join-Path $distDir "Easy2AGY-Packer.exe")

Write-Host "`n=== [5/5] Running smoke verification on all 3 binaries ===" -ForegroundColor Cyan
& (Join-Path $distDir "Easy2AGY.exe") --headless-smoke
if ($LASTEXITCODE -ne 0) { throw "Easy2AGY smoke failed" }
& (Join-Path $distDir "Easy2AGY-Setup.exe") --headless-smoke
if ($LASTEXITCODE -ne 0) { throw "Easy2AGY-Setup smoke failed" }
& (Join-Path $distDir "Easy2AGY-Packer.exe") --headless-smoke
if ($LASTEXITCODE -ne 0) { throw "Easy2AGY-Packer smoke failed" }

Write-Host "`n=== ALL DONE! Latest Antigravity-style binaries are ready in dist\ ===" -ForegroundColor Green
Get-ChildItem (Join-Path $distDir "*.exe") | Select-Object Name, @{N="MB";E={[math]::Round($_.Length/1MB,2)}}, LastWriteTime | Format-Table -AutoSize
