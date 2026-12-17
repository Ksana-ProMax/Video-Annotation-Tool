//! ffmpeg 路径解析、ffprobe 元信息探测与解码目标尺寸换算。

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::settings::DisplayPreset;

/// 视频元信息。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoMeta {
    /// 时长（秒），缺失时为 0。
    pub duration: f64,
    /// 源宽（像素）。
    pub width: u32,
    /// 源高（像素）。
    pub height: u32,
    /// 源帧率，缺失时为 0。
    pub fps: f64,
}

/// ffmpeg / ffprobe 相关错误。
#[derive(Debug, thiserror::Error)]
pub enum FfmpegError {
    #[error("未找到 ffprobe 可执行文件")]
    ProbeNotFound,
    #[error("ffprobe 执行失败({status}): {stderr}")]
    ProbeFailed { status: String, stderr: String },
    #[error("解析 ffprobe 输出失败: {0}")]
    Parse(String),
    #[error("未找到视频流: {0}")]
    NoVideoStream(String),
}

/// 解析 ffmpeg 可执行文件路径。
///
/// 顺序：显式路径 → `<exe_dir>/ffmpeg/ffmpeg[.exe]` → `VIDEO_ANNOTATOR_FFMPEG` 环境变量 → PATH。
pub fn resolve_ffmpeg(explicit: &str) -> Option<PathBuf> {
    let explicit = explicit.trim();
    if !explicit.is_empty() {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            log::info!("使用显式 ffmpeg: {}", path.display());
            return Some(path);
        }
        log::warn!("显式 ffmpeg 路径不存在，已忽略: {}", path.display());
    }

    if let Some(path) = bundled_ffmpeg() {
        log::info!("使用随包 ffmpeg: {}", path.display());
        return Some(path);
    }

    if let Some(raw) = env::var_os("VIDEO_ANNOTATOR_FFMPEG") {
        let path = PathBuf::from(raw);
        if path.is_file() {
            log::info!("使用环境变量 ffmpeg: {}", path.display());
            return Some(path);
        }
        log::warn!(
            "VIDEO_ANNOTATOR_FFMPEG 指向的文件不存在: {}",
            path.display()
        );
    }

    if let Some(path) = search_path("ffmpeg") {
        log::info!("使用 PATH 中的 ffmpeg: {}", path.display());
        return Some(path);
    }

    log::error!("未找到 ffmpeg 可执行文件");
    None
}

/// 解析 ffprobe 路径：优先取 ffmpeg 同目录同名工具，否则回退 PATH。
pub fn resolve_ffprobe(ffmpeg: &Path) -> Option<PathBuf> {
    if let Some(dir) = ffmpeg.parent() {
        let sibling = dir.join(exe_file_name("ffprobe"));
        if sibling.is_file() {
            log::info!("使用同目录 ffprobe: {}", sibling.display());
            return Some(sibling);
        }
    }
    if let Some(path) = search_path("ffprobe") {
        log::info!("使用 PATH 中的 ffprobe: {}", path.display());
        return Some(path);
    }
    log::warn!("未找到 ffprobe（与 ffmpeg 同目录或 PATH 中）");
    None
}

/// 调用 ffprobe 读取视频元信息。
pub fn probe(ffmpeg: &Path, video: &Path) -> Result<VideoMeta> {
    let ffprobe = resolve_ffprobe(ffmpeg).ok_or(FfmpegError::ProbeNotFound)?;

    let output = Command::new(&ffprobe)
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(video)
        .output()
        .with_context(|| format!("执行 ffprobe 失败: {}", ffprobe.display()))?;

    if !output.status.success() {
        let stderr = snippet(&String::from_utf8_lossy(&output.stderr));
        return Err(FfmpegError::ProbeFailed {
            status: output.status.to_string(),
            stderr,
        }
        .into());
    }

    let parsed: ProbeOutput =
        serde_json::from_slice(&output.stdout).map_err(|e| FfmpegError::Parse(e.to_string()))?;

    let stream = parsed
        .streams
        .iter()
        .find(|s| s.codec_type.as_deref() == Some("video"))
        .ok_or_else(|| FfmpegError::NoVideoStream(video.display().to_string()))?;

    let duration = parsed
        .format
        .as_ref()
        .and_then(|f| f.duration.as_deref())
        .and_then(parse_f64)
        .unwrap_or(0.0);
    let fps = stream
        .r_frame_rate
        .as_deref()
        .and_then(parse_rate)
        .or_else(|| stream.avg_frame_rate.as_deref().and_then(parse_rate))
        .unwrap_or(0.0);

    let meta = VideoMeta {
        duration,
        width: stream.width.unwrap_or(0),
        height: stream.height.unwrap_or(0),
        fps,
    };
    log::info!(
        "探测到视频 {}: {}x{} 时长 {:.3}s 帧率 {:.3}",
        video.display(),
        meta.width,
        meta.height,
        meta.duration,
        meta.fps
    );
    Ok(meta)
}

/// 换算解码目标尺寸（偶数）。
///
/// 横屏取高度为短边目标，竖屏取宽度为短边目标；Full 使用源尺寸各自取偶。
pub fn target_size(preset: DisplayPreset, meta: &VideoMeta) -> (u32, u32) {
    let w = meta.width.max(1);
    let h = meta.height.max(1);
    match preset.short_side() {
        None => (even_size(w), even_size(h)),
        Some(short) => {
            if w >= h {
                let scaled_w = ((w as f64) * short as f64 / h as f64).round() as u32;
                (even_size(scaled_w), even_size(short))
            } else {
                let scaled_h = ((h as f64) * short as f64 / w as f64).round() as u32;
                (even_size(short), even_size(scaled_h))
            }
        }
    }
}

/// 随包 ffmpeg：`<exe_dir>/ffmpeg/ffmpeg[.exe]`。
fn bundled_ffmpeg() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let dir = exe.parent()?.join("ffmpeg");
    let path = dir.join(exe_file_name("ffmpeg"));
    if path.is_file() {
        Some(path)
    } else {
        None
    }
}

/// 在 PATH 中查找可执行文件。
fn search_path(name: &str) -> Option<PathBuf> {
    let path_env = env::var_os("PATH")?;
    let file_name = exe_file_name(name);
    for dir in env::split_paths(&path_env) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(&file_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// 可执行文件名（Windows 带 .exe）。
fn exe_file_name(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_string()
    }
}

/// 向下取到最近的偶数，最小 2。
fn even_size(value: u32) -> u32 {
    let v = value & !1u32;
    if v < 2 {
        2
    } else {
        v
    }
}

/// 解析 "30000/1001" 形式的帧率。
fn parse_rate(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    match text.split_once('/') {
        Some((num, den)) => {
            let num: f64 = num.trim().parse().ok()?;
            let den: f64 = den.trim().parse().ok()?;
            if den.abs() < f64::EPSILON {
                None
            } else {
                Some(num / den)
            }
        }
        None => {
            let value: f64 = text.parse().ok()?;
            if value > 0.0 {
                Some(value)
            } else {
                None
            }
        }
    }
}

fn parse_f64(text: &str) -> Option<f64> {
    text.trim().parse::<f64>().ok()
}

/// 截取 stderr 片段用于错误信息。
fn snippet(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        "<stderr 为空>".to_string()
    } else {
        trimmed.chars().take(400).collect()
    }
}

#[derive(Debug, Deserialize)]
struct ProbeOutput {
    #[serde(default)]
    format: Option<ProbeFormat>,
    #[serde(default)]
    streams: Vec<ProbeStream>,
}

#[derive(Debug, Deserialize)]
struct ProbeFormat {
    #[serde(default)]
    duration: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ProbeStream {
    #[serde(default)]
    codec_type: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    r_frame_rate: Option<String>,
    #[serde(default)]
    avg_frame_rate: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rate_handles_fraction() {
        assert!((parse_rate("30000/1001").unwrap() - 29.970_03).abs() < 1e-3);
        assert!((parse_rate("30/1").unwrap() - 30.0).abs() < 1e-6);
        assert!(parse_rate("0/0").is_none());
        assert!(parse_rate("").is_none());
    }

    #[test]
    fn even_size_floors_to_even_min_two() {
        assert_eq!(even_size(1921), 1920);
        assert_eq!(even_size(1920), 1920);
        assert_eq!(even_size(1), 2);
        assert_eq!(even_size(0), 2);
    }

    #[test]
    fn target_size_scales_short_side() {
        let meta = VideoMeta {
            duration: 10.0,
            width: 1920,
            height: 1080,
            fps: 30.0,
        };
        assert_eq!(target_size(DisplayPreset::P480, &meta), (852, 480));
        assert_eq!(target_size(DisplayPreset::P360, &meta), (640, 360));
        assert_eq!(target_size(DisplayPreset::P1080, &meta), (1920, 1080));
        assert_eq!(target_size(DisplayPreset::Full, &meta), (1920, 1080));
    }

    #[test]
    fn target_size_handles_portrait_and_odd_source() {
        let meta = VideoMeta {
            duration: 10.0,
            width: 1080,
            height: 1920,
            fps: 30.0,
        };
        let (w, h) = target_size(DisplayPreset::P480, &meta);
        assert_eq!(w, 480);
        assert_eq!(h, 852);

        let odd = VideoMeta {
            duration: 1.0,
            width: 1001,
            height: 501,
            fps: 30.0,
        };
        let (w, h) = target_size(DisplayPreset::Full, &odd);
        assert_eq!((w, h), (1000, 500));
    }

    #[test]
    fn resolve_ffmpeg_ignores_missing_explicit_path() {
        let missing = "Z:/definitely/not/here/ffmpeg";
        if let Some(path) = resolve_ffmpeg(missing) {
            assert_ne!(path, PathBuf::from(missing));
        }
    }
}
