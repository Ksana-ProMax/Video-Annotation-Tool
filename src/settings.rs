//! 设置模型与用户配置文件读写。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// 显示档位：解码后画面的短边目标像素数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisplayPreset {
    #[serde(rename = "360p")]
    P360,
    #[serde(rename = "480p")]
    P480,
    #[serde(rename = "720p")]
    P720,
    #[serde(rename = "1080p")]
    P1080,
    #[serde(rename = "full")]
    Full,
}

impl Default for DisplayPreset {
    fn default() -> Self {
        Self::default_preset()
    }
}

impl DisplayPreset {
    /// 全部档位，供 UI 下拉框枚举使用。
    pub const ALL: [DisplayPreset; 5] =
        [Self::P360, Self::P480, Self::P720, Self::P1080, Self::Full];

    /// 默认档位：480p。
    pub fn default_preset() -> Self {
        Self::P480
    }

    /// 短边目标像素数；Full 返回 None 表示沿用源尺寸。
    pub fn short_side(&self) -> Option<u32> {
        match self {
            Self::P360 => Some(360),
            Self::P480 => Some(480),
            Self::P720 => Some(720),
            Self::P1080 => Some(1080),
            Self::Full => None,
        }
    }

    /// UI 展示名：360p / 480p / 720p / 1080p / full。
    pub fn label(&self) -> &'static str {
        match self {
            Self::P360 => "360p",
            Self::P480 => "480p",
            Self::P720 => "720p",
            Self::P1080 => "1080p",
            Self::Full => "full",
        }
    }

    /// 按展示名反查档位，忽略大小写。
    pub fn from_label(label: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|p| p.label().eq_ignore_ascii_case(label.trim()))
    }
}

/// 吸附距离默认值（px）：绘制时间区域时靠近播放指针/节点记号即自动吸附。
pub const SNAP_DISTANCE_PX_DEFAULT: u32 = 10;
/// 吸附距离可调范围（px）。
pub const SNAP_DISTANCE_PX_RANGE: (u32, u32) = (0, 200);

/// 吸附距离（px），钳制到可调范围内；0 表示关闭吸附。
pub fn clamp_snap_distance_px(v: u32) -> u32 {
    v.clamp(SNAP_DISTANCE_PX_RANGE.0, SNAP_DISTANCE_PX_RANGE.1)
}

/// 用户配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// 显示档位。
    pub display_preset: DisplayPreset,
    /// ffmpeg 可执行文件路径，空表示自动解析。
    pub ffmpeg_path: String,
    /// 吸附距离（px）：绘制时间区域时吸附到播放指针/节点记号的像素半径。
    pub snap_distance_px: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            display_preset: DisplayPreset::default(),
            ffmpeg_path: String::new(),
            snap_distance_px: SNAP_DISTANCE_PX_DEFAULT,
        }
    }
}

impl Settings {
    /// 配置目录：Windows 为 %APPDATA%\VideoAnnotator，Linux 为 $XDG_CONFIG_HOME/VideoAnnotator（未设置则 ~/.config/VideoAnnotator）。
    ///
    /// 使用 `dirs` crate 定位系统配置目录（Windows→Roaming AppData，Linux→XDG_CONFIG_HOME 或 ~/.config）；
    /// dirs 不可用时回退到环境变量手工推导。
    pub fn config_dir() -> PathBuf {
        let base = dirs::config_dir()
            .or_else(|| env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
            .or_else(|| env::var_os("APPDATA").map(PathBuf::from))
            .or_else(|| dirs::home_dir().map(|h| h.join(".config")));
        match base {
            Some(dir) => dir.join("VideoAnnotator"),
            None => PathBuf::from("VideoAnnotator"),
        }
    }

    /// 配置文件路径：config_dir()/settings.json。
    pub fn config_file() -> PathBuf {
        Self::config_dir().join("settings.json")
    }

    /// 读取配置；文件缺失或解析失败时返回默认值并记录 warn 日志。
    pub fn load() -> Settings {
        Self::load_from(&Self::config_file())
    }

    /// 从指定路径读取配置，语义同 [`Settings::load`]。
    pub fn load_from(path: &Path) -> Settings {
        match fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Settings>(&text) {
                Ok(s) => {
                    log::info!("已加载设置 {}", path.display());
                    s
                }
                Err(e) => {
                    log::warn!("设置文件解析失败({e})，回退默认设置: {}", path.display());
                    Self::default()
                }
            },
            Err(e) => {
                log::warn!("读取设置文件失败({e})，使用默认设置: {}", path.display());
                Self::default()
            }
        }
    }

    /// 原子写入配置：先写临时文件再改名。
    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::config_file())
    }

    /// 写入指定路径，语义同 [`Settings::save`]。
    pub fn save_to(&self, path: &Path) -> Result<()> {
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(dir).with_context(|| format!("创建配置目录失败: {}", dir.display()))?;

        let text = serde_json::to_string_pretty(self).context("序列化设置失败")?;
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("settings.json");
        let tmp = path.with_file_name(format!("{file_name}.tmp"));

        fs::write(&tmp, text)
            .with_context(|| format!("写入临时配置文件失败: {}", tmp.display()))?;
        // Windows 的 rename 不能覆盖已存在文件，先删除旧文件再改名。
        if path.exists() {
            fs::remove_file(path)
                .with_context(|| format!("删除旧配置文件失败: {}", path.display()))?;
        }
        fs::rename(&tmp, path).with_context(|| format!("改名配置文件失败: {}", path.display()))?;

        log::info!("设置已保存 {}", path.display());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("video-annotator-test-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("创建临时目录失败");
        dir
    }

    #[test]
    fn config_dir_under_user_dir() {
        let dir = Settings::config_dir();
        assert!(dir.is_absolute(), "配置目录应为绝对路径: {dir:?}");
        assert!(
            dir.ends_with("VideoAnnotator"),
            "配置目录名应为 VideoAnnotator"
        );
        let xdg = env::var_os("XDG_CONFIG_HOME");
        if cfg!(windows) || xdg.is_none() {
            let home = dirs::home_dir().expect("无法确定用户目录");
            assert!(dir.starts_with(home), "配置目录应位于用户目录下: {dir:?}");
        }
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("settings.json");
        let want = Settings {
            display_preset: DisplayPreset::P1080,
            ffmpeg_path: "/opt/ffmpeg/ffmpeg".to_string(),
            snap_distance_px: 12,
        };
        want.save_to(&path).expect("保存设置失败");
        let got = Settings::load_from(&path);
        assert_eq!(got, want);
        assert_eq!(got.display_preset.short_side(), Some(1080));
        fs::remove_dir_all(&dir).expect("清理临时目录失败");
    }

    #[test]
    fn bad_json_falls_back_to_default() {
        let dir = temp_dir("badjson");
        let path = dir.join("settings.json");
        fs::write(&path, "{ not json").expect("写入坏配置失败");
        let got = Settings::load_from(&path);
        assert_eq!(got.display_preset, DisplayPreset::default_preset());
        assert_eq!(got.display_preset, DisplayPreset::P480);
        assert!(got.ffmpeg_path.is_empty());
        assert_eq!(got.snap_distance_px, SNAP_DISTANCE_PX_DEFAULT);
        fs::remove_dir_all(&dir).expect("清理临时目录失败");
    }

    #[test]
    fn missing_file_falls_back_to_default() {
        let dir = temp_dir("missing");
        let got = Settings::load_from(&dir.join("nope.json"));
        assert_eq!(got, Settings::default());
        fs::remove_dir_all(&dir).expect("清理临时目录失败");
    }

    #[test]
    fn preset_serde_uses_short_labels() {
        let json = serde_json::to_string(&DisplayPreset::P720).expect("序列化失败");
        assert_eq!(json, "\"720p\"");
        let back: DisplayPreset = serde_json::from_str("\"full\"").expect("反序列化失败");
        assert_eq!(back, DisplayPreset::Full);
        assert_eq!(DisplayPreset::Full.short_side(), None);
    }

    #[test]
    fn old_config_without_snap_distance_uses_default() {
        let dir = temp_dir("oldsnap");
        let path = dir.join("settings.json");
        // 旧版本配置里没有 snap_distance_px，读取时必须回退默认值而不是失败。
        fs::write(&path, r#"{"display_preset":"720p","ffmpeg_path":""}"#).expect("写入旧配置失败");
        let got = Settings::load_from(&path);
        assert_eq!(got.display_preset, DisplayPreset::P720);
        assert_eq!(got.snap_distance_px, SNAP_DISTANCE_PX_DEFAULT);
        fs::remove_dir_all(&dir).expect("清理临时目录失败");
    }

    #[test]
    fn snap_distance_is_clamped_to_range() {
        assert_eq!(clamp_snap_distance_px(0), 0);
        assert_eq!(clamp_snap_distance_px(12), 12);
        assert_eq!(clamp_snap_distance_px(999), SNAP_DISTANCE_PX_RANGE.1);
    }
}
