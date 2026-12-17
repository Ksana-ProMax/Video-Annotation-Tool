# Windows x64 构建 + 打包脚本
# 用法: powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1
# 产物: dist\windows-x64\video-annotator.exe + ffmpeg\*.exe + fonts\NotoSansSC.ttf

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# 优先用宿主默认目标（x86_64-pc-windows-msvc）；失败则退回 MinGW 的 GNU 目标
$built = $false
$target = ''

Write-Host '[build] 尝试默认目标 (x86_64-pc-windows-msvc)'
cargo build --release
if ($LASTEXITCODE -eq 0) { $built = $true }

if (-not $built) {
    $gcc = Get-Command gcc.exe -ErrorAction SilentlyContinue
    if (-not $gcc) {
        $gcc = Get-ChildItem "$env:LOCALAPPDATA\Microsoft\WinGet" -Recurse -Filter 'gcc.exe' -ErrorAction SilentlyContinue |
            Select-Object -First 1
    }
    if (-not $gcc) { throw '默认目标编译失败，且未找到 MinGW 的 gcc.exe' }
    $target = 'x86_64-pc-windows-gnu'
    $binDir = Split-Path -Parent $gcc.Source
    if (-not $binDir) { $binDir = Split-Path -Parent $gcc.FullName }
    Write-Host "[build] 回退到 GNU 目标，链接器目录 $binDir"
    $env:PATH = "$binDir;$env:PATH"
    cargo build --release --target $target
    if ($LASTEXITCODE -ne 0) { throw "cargo build 失败 (exit $LASTEXITCODE)" }
}

$exeName = 'video-annotator.exe'
$exeDir = Join-Path $root 'target\release'
if ($target) { $exeDir = Join-Path $root "target\$target\release" }
$exe = Join-Path $exeDir $exeName
if (-not (Test-Path $exe)) { throw "未找到构建产物: $exe" }

$dist = Join-Path $root 'dist\windows-x64'
New-Item -ItemType Directory -Force -Path $dist | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $dist 'ffmpeg') | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $dist 'fonts') | Out-Null

Copy-Item $exe $dist -Force
Copy-Item 'assets\ffmpeg\windows-x64\ffmpeg.exe' (Join-Path $dist 'ffmpeg') -Force
Copy-Item 'assets\ffmpeg\windows-x64\ffprobe.exe' (Join-Path $dist 'ffmpeg') -Force
Copy-Item 'assets\fonts\NotoSansSC.ttf' (Join-Path $dist 'fonts') -Force

Write-Host "[build] 完成 -> $dist"
Get-ChildItem $dist -Recurse | Select-Object FullName, Length
