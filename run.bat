@echo off
rem Build (if needed) and start yt-guest from the project folder,
rem so that .\bin\mpv.exe and .\bin\yt-dlp.exe are found.
cd /d "%~dp0"

if not exist "target\release\yt-guest.exe" (
  echo building yt-guest...
  cargo build --release || exit /b 1
)

start "" "target\release\yt-guest.exe"
