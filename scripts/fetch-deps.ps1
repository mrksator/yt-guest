# Fetches the sidecar binaries needed by yt-guest into .\bin
#   yt-dlp.exe  - anonymous YouTube extraction & downloading
#   mpv.exe     - playback engine (embedded into the app window)
#   ffmpeg.exe  - merges separate video+audio streams when downloading
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File scripts\fetch-deps.ps1
#   powershell -ExecutionPolicy Bypass -File scripts\fetch-deps.ps1 -SkipFfmpeg

param([switch]$WithFfmpeg, [switch]$SkipFfmpeg)

$ErrorActionPreference = 'Stop'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$root = Split-Path -Parent $PSScriptRoot
$bin  = Join-Path $root 'bin'
New-Item -ItemType Directory -Force -Path $bin | Out-Null

function Get-Dep([string]$url, [string]$dest) {
    Write-Host "downloading $url"
    Invoke-WebRequest -Uri $url -OutFile $dest -UseBasicParsing
}

function Install-Bin([string]$src, [string]$dest, [string]$name) {
    try {
        Copy-Item $src $dest -Force
        Write-Host "installed $name"
    } catch {
        Write-Warning "could not replace $dest (file is in use?). Keeping the existing $name - close yt-guest / mpv and re-run to update it."
    }
}

$tmp = Join-Path $env:TEMP 'yt-guest-deps'
New-Item -ItemType Directory -Force -Path $tmp | Out-Null

# --- yt-dlp -------------------------------------------------------------------
$ytdlp_tmp = Join-Path $tmp 'yt-dlp.exe'
Get-Dep 'https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe' $ytdlp_tmp
Install-Bin $ytdlp_tmp (Join-Path $bin 'yt-dlp.exe') 'yt-dlp.exe'

# --- mpv (shinchiro win64 build) ---------------------------------------------
$headers = @{ 'User-Agent' = 'yt-guest' }
$api = Invoke-RestMethod -Uri 'https://api.github.com/repos/shinchiro/mpv-winbuild-cmake/releases/latest' -Headers $headers
$asset = $api.assets | Where-Object { $_.name -match '^mpv-x86_64-\d{8}-git-.*\.7z$' } | Select-Object -First 1
if (-not $asset) { throw 'could not find an mpv x86_64 release asset' }

$archive = Join-Path $tmp $asset.name
Get-Dep $asset.browser_download_url $archive

# 7zr.exe is a tiny standalone .7z extractor from the 7-Zip authors
$sevenzr = Join-Path $tmp '7zr.exe'
if (-not (Test-Path $sevenzr)) { Get-Dep 'https://www.7-zip.org/a/7zr.exe' $sevenzr }

$extract = Join-Path $tmp 'mpv'
if (Test-Path $extract) { Remove-Item -Recurse -Force $extract }
& $sevenzr x $archive "-o$extract" -y | Out-Null
$mpv = Get-ChildItem -Path $extract -Recurse -Filter 'mpv.exe' | Select-Object -First 1
if (-not $mpv) { throw 'mpv.exe not found inside the archive' }
Install-Bin $mpv.FullName (Join-Path $bin 'mpv.exe') 'mpv.exe'

# --- QuickJS (tiny JS runtime for yt-dlp's YouTube challenge solver) -----------
$qjs_tmp = Join-Path $tmp 'qjs.exe'
try {
    $qapi = Invoke-RestMethod -Uri 'https://api.github.com/repos/quickjs-ng/quickjs/releases/latest' -Headers $headers
    $qasset = $qapi.assets | Where-Object { $_.name -eq 'qjs-windows-x86_64.exe' } | Select-Object -First 1
    if (-not $qasset) { throw 'qjs-windows-x86_64.exe not found in the latest quickjs-ng release' }
    Get-Dep $qasset.browser_download_url $qjs_tmp
} catch {
    Write-Warning "quickjs release lookup failed ($($_.Exception.Message)), using pinned v0.18.0"
    Get-Dep 'https://github.com/quickjs-ng/quickjs/releases/download/v0.18.0/qjs-windows-x86_64.exe' $qjs_tmp
}
Install-Bin $qjs_tmp (Join-Path $bin 'qjs.exe') 'qjs.exe'

# --- ffmpeg (needed to merge video+audio on download) --------------------------
if (-not $SkipFfmpeg) {
    $zip = Join-Path $tmp 'ffmpeg.zip'
    Get-Dep 'https://github.com/BtbN/FFmpeg-Builds/releases/latest/download/ffmpeg-master-latest-win64-gpl.zip' $zip
    $ffdir = Join-Path $tmp 'ffmpeg'
    if (Test-Path $ffdir) { Remove-Item -Recurse -Force $ffdir }
    Expand-Archive -Path $zip -DestinationPath $ffdir -Force
    $ffexe = Get-ChildItem -Path $ffdir -Recurse -Filter 'ffmpeg.exe' | Select-Object -First 1
    if (-not $ffexe) { throw 'ffmpeg.exe not found inside the archive' }
    Install-Bin $ffexe.FullName (Join-Path $bin 'ffmpeg.exe') 'ffmpeg.exe'
}

Write-Host ''
Write-Host "done. binaries in $bin :"
Get-ChildItem $bin | Select-Object Name, @{ n = 'MB'; e = { [math]::Round($_.Length / 1MB, 1) } } | Format-Table -AutoSize
