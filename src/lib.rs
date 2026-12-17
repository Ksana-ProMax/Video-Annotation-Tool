//! 视频标注工具核心库：设置持久化、ffmpeg 集成、播放引擎。
//! 界面层（timeline/app）在此之上构建。

pub mod annotation;
pub mod app;
pub mod ffmpeg;
pub mod player;
pub mod settings;
pub mod timeline;

pub use ffmpeg::{probe, resolve_ffmpeg, resolve_ffprobe, target_size, VideoMeta};
pub use player::{Player, RgbFrame};
pub use settings::{DisplayPreset, Settings};
