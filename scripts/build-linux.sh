#!/usr/bin/env bash
# Linux x64 构建 + 打包脚本（在 WSL / Linux 上运行）
# 用法: bash scripts/build-linux.sh
# 产物: dist/linux-x64/video-annotator + dist/linux-x64/ffmpeg/{ffmpeg,ffprobe}

set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

# 在 WSL 下把构建产物放到 WSL 本地磁盘，避免 /mnt/e 的 I/O 拖慢编译
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/video-annotator-target}"

TARGET=x86_64-unknown-linux-gnu
cargo build --release --target "$TARGET"

dist="$root/dist/linux-x64"
mkdir -p "$dist/ffmpeg" "$dist/fonts"
cp "$CARGO_TARGET_DIR/$TARGET/release/video-annotator" "$dist/"
cp assets/ffmpeg/linux-x64/ffmpeg assets/ffmpeg/linux-x64/ffprobe "$dist/ffmpeg/"
cp assets/fonts/NotoSansSC.ttf "$dist/fonts/"
chmod +x "$dist/video-annotator" "$dist/ffmpeg/ffmpeg" "$dist/ffmpeg/ffprobe"

echo "[build] 完成 -> $dist"
ls -lR "$dist"
