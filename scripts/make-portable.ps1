# Builds yt-guest in release mode and packs a ready-to-run portable folder
# plus a zip archive into .\dist (hand this to friends - no Rust needed).
#
# The portable folder layout:
#   yt-guest.exe        - the app (static CRT, no VC++ redistributable needed)
#   bin\mpv.exe         - playback engine (embedded into the window)
#   bin\yt-dlp.exe      - anonymous YouTube extraction / downloading
#   bin\qjs.exe         - QuickJS runtime for yt-dlp's YouTube challenge solver
#   bin\ffmpeg.exe      - merges video+audio and converts audio to MP3
#   README.md           - docs
#   THIRD-PARTY.txt     - notes about the bundled third-party tools
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File scripts\make-portable.ps1
#   powershell -ExecutionPolicy Bypass -File scripts\make-portable.ps1 -NoZip

param([switch]$NoZip)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    Write-Host 'building release exe...'
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }

    $dist = Join-Path $root 'dist'
    $name = 'yt-guest-portable'
    $out = Join-Path $dist $name
    if (Test-Path $out) { Remove-Item -Recurse -Force $out }
    New-Item -ItemType Directory -Force -Path (Join-Path $out 'bin') | Out-Null

    Copy-Item (Join-Path $root 'target\release\yt-guest.exe') (Join-Path $out 'yt-guest.exe')
    Copy-Item (Join-Path $root 'README.md') (Join-Path $out 'README.md')
    if (Test-Path (Join-Path $root 'LICENSE')) {
        Copy-Item (Join-Path $root 'LICENSE') (Join-Path $out 'LICENSE')
    }

    $missing = @()
    foreach ($exe in @('mpv.exe', 'yt-dlp.exe', 'qjs.exe', 'ffmpeg.exe')) {
        $src = Join-Path $root "bin\$exe"
        if (Test-Path $src) {
            Copy-Item $src (Join-Path $out "bin\$exe")
        } else {
            $missing += $exe
        }
    }
    if ($missing.Count -gt 0) {
        Write-Warning ("not found in bin: " + ($missing -join ', ') + " - run scripts\fetch-deps.ps1 first")
    }

    @'
yt-guest portable package
=========================

Run yt-guest.exe. The bin\ folder must stay next to it.
License and copyright: see LICENSE (author: markusator, https://github.com/mrksator).

Bundled third-party tools (not part of yt-guest itself):
  mpv      - GPLv2+    https://mpv.io               source: https://github.com/mpv-player/mpv
  yt-dlp   - Unlicense https://github.com/yt-dlp/yt-dlp
  ffmpeg   - GPL      https://ffmpeg.org            source: https://github.com/FFmpeg/FFmpeg
  quickjs  - MIT      https://github.com/quickjs-ng/quickjs (qjs.exe, JS runtime for yt-dlp)

yt-dlp needs periodic updates to keep working with YouTube: yt-guest checks for
an update automatically once a day on startup and also has a small refresh
button next to "YT-DLP" on the main screen. A fresh yt-dlp.exe can also be
dropped into bin\ manually.
'@ | Set-Content -Path (Join-Path $out 'THIRD-PARTY.txt') -Encoding UTF8

    Write-Host ''
    Write-Host "portable folder: $out"
    Get-ChildItem $out -Recurse -File | ForEach-Object {
        '{0,-18} {1,8:N1} MB' -f $_.Name, ($_.Length / 1MB)
    }

    if (-not $NoZip) {
        $zip = Join-Path $dist "$name.zip"
        if (Test-Path $zip) { Remove-Item -Force $zip }
        Write-Host ''
        Write-Host 'packing zip (may take a minute)...'
        Compress-Archive -Path (Join-Path $out '*') -DestinationPath $zip -CompressionLevel Optimal
        '{0}  ({1:N1} MB)' -f $zip, ((Get-Item $zip).Length / 1MB)
    }
} finally {
    Pop-Location
}
