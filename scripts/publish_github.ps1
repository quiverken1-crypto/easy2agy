param(
    [string]$Repo = "",
    [string]$Tag = "",
    [string]$Notes = "Easy2AGY 更新推送（包含最新界面优化与功能修复）",
    [switch]$UploadLocalWin64
)

$ErrorActionPreference = "Stop"
Set-Location (Split-Path -Parent $PSScriptRoot)

Write-Host "=== Easy2AGY GitHub 同步与家庭更新推送工具 ===" -ForegroundColor Cyan

if (-not (Get-Command git -ErrorAction SilentlyContinue)) { throw "未找到 git，请先安装 Git。" }
if (-not (Get-Command gh -ErrorAction SilentlyContinue)) { throw "未找到 gh (GitHub CLI)，请先安装并执行 gh auth login。" }

# 1. Verify GitHub login
gh auth status | Out-Null
if ($LASTEXITCODE -ne 0) { throw "请先运行 gh auth login 登录您的 GitHub 账号。" }

$ghUser = (gh api user --jq ".login").Trim()
if ([string]::IsNullOrWhiteSpace($Repo)) {
    $Repo = "$ghUser/easy2agy"
}

# 2. Initialize local git repo safely
if (-not (Test-Path ".git")) {
    Write-Host "[1/4] 初始化本地 Git 仓库..." -ForegroundColor Yellow
    git init -b main | Out-Null
}

# Safety scan: ensure NO Clash subscription secrets or dist executables are tracked
$stagedCheck = git status --short
if ($stagedCheck -match "preset\.json|provider\.yaml|state\.json|bridge\.json|\.exe$") {
    Write-Host "安全警告：检测到敏感文件未被忽略，已中止推送！请检查 .gitignore。" -ForegroundColor Red
    exit 1
}

git add -A
$hasChanges = git status --porcelain
if ($hasChanges) {
    $commitMsg = if ($Tag) { "chore: release $Tag" } else { "chore: sync Easy2AGY source" }
    git commit -m $commitMsg | Out-Null
    Write-Host "[2/4] 已提交最新代码改动。" -ForegroundColor Green
} else {
    Write-Host "[2/4] 代码无新改动，跳过 commit。" -ForegroundColor DarkGray
}

# 3. Create public GitHub repo if missing (public allows family PCs to pull OTA releases without tokens)
$prevEap = $ErrorActionPreference
$ErrorActionPreference = "Continue"
gh repo view $Repo 2>&1 | Out-Null
$repoExists = ($LASTEXITCODE -eq 0)
$ErrorActionPreference = $prevEap

if (-not $repoExists) {
    Write-Host "[3/4] 正在 GitHub 创建公开仓库 $Repo（仅含源码，不含任何私人订阅）..." -ForegroundColor Yellow
    gh repo create $Repo --public --source=. --remote=origin --push
    if ($LASTEXITCODE -ne 0) { throw "创建并推送 GitHub 仓库失败。" }
} else {
    $remotes = git remote
    if ($remotes -notcontains "origin") {
        git remote add origin "https://github.com/$Repo.git"
    }
    Write-Host "[3/4] 正在同步代码到 https://github.com/$Repo ..." -ForegroundColor Yellow
    git push -u origin main
    if ($LASTEXITCODE -ne 0) { throw "推送到 GitHub 失败。" }
}

# 4. Determine release tag from Cargo.toml if not provided
if ([string]::IsNullOrWhiteSpace($Tag)) {
    $cargoVer = (Select-String -Path "Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
    $Tag = "v$cargoVer"
}

Write-Host "[4/4] 正在发布标签 $Tag 到 GitHub Releases..." -ForegroundColor Yellow
git tag -f $Tag
git push -f origin $Tag

if ($UploadLocalWin64 -and (Test-Path "dist\Easy2AGY.exe")) {
    $tmpDir = Join-Path $env:TEMP ("e2agy_rel_" + (Get-Random))
    New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null
    $winAsset = Join-Path $tmpDir "Easy2AGY-windows-x64.exe"
    Copy-Item "dist\Easy2AGY.exe" $winAsset
    $hash = (Get-FileHash $winAsset -Algorithm SHA256).Hash.ToLower()
    "$hash  Easy2AGY-windows-x64.exe" | Set-Content (Join-Path $tmpDir "sha256sums.txt") -Encoding ASCII

    $preArgs = @()
    if ($Tag -match "-") { $preArgs += "--prerelease" }

    $prevEap2 = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    gh release view $Tag --repo $Repo 2>&1 | Out-Null
    $relExists = ($LASTEXITCODE -eq 0)
    $ErrorActionPreference = $prevEap2

    if ($relExists) {
        gh release upload $Tag $winAsset (Join-Path $tmpDir "sha256sums.txt") --repo $Repo --clobber
    } else {
        gh release create $Tag $winAsset (Join-Path $tmpDir "sha256sums.txt") `
            --repo $Repo --title "Easy2AGY $Tag" --notes $Notes @preArgs
    }
    Remove-Item -Recurse -Force $tmpDir -ErrorAction SilentlyContinue
    Write-Host "`n已立即上传本机编译的 Windows x64 更新包！家人端现在就能检测到 $Tag 并一键更新。" -ForegroundColor Green
} else {
    Write-Host "`n已推送标签 $Tag！GitHub Actions 正在自动编译 Windows (x64/ARM64) 与 macOS (arm64/x64) 并发布 Release。" -ForegroundColor Green
}

Write-Host "仓库地址：https://github.com/$Repo/releases" -ForegroundColor Cyan
