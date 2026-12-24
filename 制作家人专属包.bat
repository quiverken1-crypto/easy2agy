@echo off
if exist "%~dp0dist\Easy2AGY-Packer.exe" (
    start "" "%~dp0dist\Easy2AGY-Packer.exe"
) else (
    powershell -NoProfile -ExecutionPolicy Bypass -Command "Add-Type -AssemblyName PresentationFramework; [System.Windows.MessageBox]::Show('Please double-click build script first to compile dist\Easy2AGY-Packer.exe!', 'Easy2AGY')"
)
