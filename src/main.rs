//! 应用入口：日志初始化、设置载入、ffmpeg 解析与 eframe 窗口启动。

use std::fs;
use std::path::{Path, PathBuf};

use video_annotator::app::{install_fonts, VideoAnnotatorApp};
use video_annotator::ffmpeg::resolve_ffmpeg;
use video_annotator::settings::Settings;

/// 窗口标题。
const WINDOW_TITLE: &str = "视频标注工具";
/// 日志文件大小上限（字节），超过则轮转。
const LOG_MAX_BYTES: u64 = 1024 * 1024;
/// 保留的历史日志份数（annotator.log.1 ~ .3）。
const LOG_HISTORY: usize = 3;

fn main() -> eframe::Result {
    init_logger();
    log::info!("{WINDOW_TITLE} 启动");

    let settings = Settings::load();
    let ffmpeg = resolve_ffmpeg(&settings.ffmpeg_path);
    match ffmpeg {
        Some(path) => log::info!("ffmpeg 路径：{}", path.display()),
        None => log::warn!("未找到 ffmpeg，请在 设置 中指定路径"),
    }
    log::info!(
        "设置：显示档位 {}，ffmpeg 路径 {:?}",
        settings.display_preset.label(),
        settings.ffmpeg_path
    );

    if std::env::args().any(|arg| arg == "--smoke-test") {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        log::info!("冒烟测试模式：字体与设置加载完成，退出");
        return Ok(());
    }

    let auto_open = parse_auto_open();
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(WINDOW_TITLE)
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 600.0]),
        ..Default::default()
    };

    let result = eframe::run_native(
        WINDOW_TITLE,
        native_options,
        Box::new(|cc| {
            install_fonts(&cc.egui_ctx);
            Ok(Box::new(VideoAnnotatorApp::new(
                settings.clone(),
                auto_open.clone(),
            )))
        }),
    );
    match &result {
        Ok(()) => log::info!("{WINDOW_TITLE} 正常退出"),
        Err(e) => log::error!("{WINDOW_TITLE} 异常退出: {e}"),
    }
    result
}

/// 初始化日志：同时输出到控制台与配置文件目录下的日志文件。
fn init_logger() {
    let log_dir = Settings::config_dir().join("logs");
    let _ = fs::create_dir_all(&log_dir);
    let log_file = log_dir.join("annotator.log");
    // 轮转必须在打开文件之前，否则新日志会追加到旧文件里。
    let rotated = rotate_log_if_needed(&log_file);
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_file)
        .ok();

    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    match file {
        // env_logger 只支持单一目标，用 tee 写入器同时输出到文件与控制台。
        Some(file) => {
            builder.target(env_logger::Target::Pipe(Box::new(TeeWriter::new(file))));
        }
        None => {
            builder.target(env_logger::Target::Stdout);
        }
    }
    if let Err(e) = builder.try_init() {
        eprintln!("日志初始化失败: {e}");
    }
    if rotated {
        log::info!("日志文件超过 {} 字节，已轮转", LOG_MAX_BYTES);
    }
}

/// 日志文件超过上限时轮转：log → .1，.1 → .2，.2 → .3，超出的 .3 删除。
fn rotate_log_if_needed(log_file: &Path) -> bool {
    let Ok(meta) = fs::metadata(log_file) else {
        return false;
    };
    if meta.len() <= LOG_MAX_BYTES {
        return false;
    }
    let _ = fs::remove_file(history_path(log_file, LOG_HISTORY));
    for i in (1..LOG_HISTORY).rev() {
        let from = history_path(log_file, i);
        if from.exists() {
            let _ = fs::rename(&from, history_path(log_file, i + 1));
        }
    }
    let _ = fs::rename(log_file, history_path(log_file, 1));
    true
}

/// 历史日志文件路径（annotator.log.1 / .2 / .3）。
fn history_path(log_file: &Path, index: usize) -> PathBuf {
    let mut name = log_file
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(format!(".{index}"));
    log_file.with_file_name(name)
}

/// 解析 `--open <视频路径>` 调试参数。
fn parse_auto_open() -> Option<std::path::PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--open" {
            return args.next().map(std::path::PathBuf::from);
        }
    }
    None
}

/// 同时写入日志文件与控制台的写入器。
struct TeeWriter {
    /// 日志文件。
    file: std::sync::Mutex<std::fs::File>,
}

impl TeeWriter {
    /// 新建写入器。
    fn new(file: std::fs::File) -> Self {
        Self {
            file: std::sync::Mutex::new(file),
        }
    }
}

impl std::io::Write for TeeWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        {
            let mut file = self.file.lock().expect("日志文件锁中毒");
            file.write_all(buf)?;
            file.flush()?;
        }
        let mut stdout = std::io::stdout();
        stdout.write_all(buf)?;
        stdout.flush()?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.lock().expect("日志文件锁中毒").flush()?;
        std::io::stdout().flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用的临时日志目录（按用例区分，避免并行冲突）。
    fn test_dir(case: &str) -> PathBuf {
        std::env::temp_dir().join(format!("video_annotator_log_rotate_{case}"))
    }

    #[test]
    fn rotate_log_shifts_history_and_keeps_three_files() {
        let dir = test_dir("shift");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let log_file = dir.join("annotator.log");
        let big = vec![b'x'; LOG_MAX_BYTES as usize + 1];

        fs::write(&log_file, &big).unwrap();
        fs::write(history_path(&log_file, 1), b"one").unwrap();
        fs::write(history_path(&log_file, 2), b"two").unwrap();
        fs::write(history_path(&log_file, 3), b"three").unwrap();

        assert!(rotate_log_if_needed(&log_file));
        assert!(!log_file.exists());
        assert_eq!(fs::read(history_path(&log_file, 1)).unwrap(), big);
        assert_eq!(
            fs::read(history_path(&log_file, 2)).unwrap(),
            b"one".to_vec()
        );
        assert_eq!(
            fs::read(history_path(&log_file, 3)).unwrap(),
            b"two".to_vec()
        );

        // 再次轮转：最旧的 .3 被丢弃，.2 → .3，.1 → .2。
        fs::write(&log_file, &big).unwrap();
        assert!(rotate_log_if_needed(&log_file));
        assert_eq!(fs::read(history_path(&log_file, 2)).unwrap(), big);
        assert_eq!(
            fs::read(history_path(&log_file, 3)).unwrap(),
            b"one".to_vec()
        );
        assert!(!history_path(&log_file, 4).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotate_log_keeps_small_file() {
        let dir = test_dir("small");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let log_file = dir.join("annotator.log");
        fs::write(&log_file, b"small").unwrap();

        assert!(!rotate_log_if_needed(&log_file));
        assert!(log_file.exists());
        assert!(!history_path(&log_file, 1).exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
