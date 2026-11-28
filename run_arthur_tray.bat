@echo off
title Arthur GPT - Background Tray Daemon
cd /d "C:\arthur_antigravity_shi\projects\arthur_gpt"

:: Ensure Ollama is running
curl -s http://127.0.0.1:11434/api/tags >nul 2>&1
if %errorlevel% neq 0 (
    echo Starting Ollama background engine...
    set "OLLAMA_MODELS=C:\arthur_antigravity_shi\ai\models"
    start "" /b "%LOCALAPPDATA%\Programs\Ollama\ollama.exe" serve
    timeout /t 3 /nobreak >nul
)

:: Launch Arthur GPT System Tray Daemon
if exist "target\release\tray.exe" (
    start "" "target\release\tray.exe"
) else (
    start "" "target\debug\tray.exe"
)
