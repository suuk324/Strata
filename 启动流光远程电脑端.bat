@echo off
chcp 65001 >nul
cd /d "%~dp0"
if exist "host-windows\target\release\lumadesk-host.exe" (
    start "" "host-windows\target\release\lumadesk-host.exe"
) else (
    echo 尚未找到正式版程序，正在尝试编译...
    cd host-windows
    cargo build --release -p lumadesk-host
    start "" "target\release\lumadesk-host.exe"
)
