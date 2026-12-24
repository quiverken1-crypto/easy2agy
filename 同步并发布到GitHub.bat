@echo off
chcp 65001 >nul
echo ====================================================
echo   Easy2AGY GitHub 同步与家庭 OTA 更新推送
echo   （仅同步纯净开源代码与构建产物，严禁上传私人订阅）
echo ====================================================
echo.
set /p VER_TAG=请输入发布版本号（直接回车则自动使用 Cargo.toml 当前版本）: 
set /p FAST_UP=是否立即上传本机 dist\Easy2AGY.exe 供家人秒速测试更新？(Y/n): 

if /i "%FAST_UP%"=="n" (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\publish_github.ps1" -Tag "%VER_TAG%"
) else (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\publish_github.ps1" -Tag "%VER_TAG%" -UploadLocalWin64
)
echo.
pause
