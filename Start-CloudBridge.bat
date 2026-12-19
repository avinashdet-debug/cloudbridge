@echo off
title CloudBridge Download Manager
cd /d "%~dp0"
if exist "cloudbridge.exe" (
    "cloudbridge.exe" ui
) else if exist "target\release\cloudbridge.exe" (
    "target\release\cloudbridge.exe" ui
) else (
    echo Build not found. Run: cargo build --release
    pause
)
