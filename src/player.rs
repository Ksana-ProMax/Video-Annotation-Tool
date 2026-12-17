//! 播放引擎：ffmpeg 解码子进程 + 有界帧通道 + 挂钟时钟。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError};
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};

use crate::ffmpeg::{probe, target_size, VideoMeta};
use crate::settings::DisplayPreset;

/// 解码帧率，与 ffmpeg 的 fps=30 滤镜保持一致。
pub const FPS: f64 = 30.0;

/// 帧缓冲容量；写满后读取线程阻塞，ffmpeg 写端随之阻塞，暂停时不丢帧。
pub const FRAME_QUEUE_CAPACITY: usize = 4;

/// 预取首帧的等待上限。
const PREROLL_TIMEOUT: Duration = Duration::from_secs(3);

/// 一帧 RGB24 图像（无 alpha）。
#[derive(Debug, Clone)]
pub struct RgbFrame {
    /// 图像宽（像素）。
    pub width: u32,
    /// 图像高（像素）。
    pub height: u32,
    /// 像素数据，长度 = width * height * 3。
    pub pixels: Vec<u8>,
}

impl RgbFrame {
    /// 像素数据字节长度。
    pub fn byte_len(&self) -> usize {
        (self.width as usize) * (self.height as usize) * 3
    }
}

/// 一个解码会话：帧通道 + 子进程。
struct Session {
    rx: Receiver<RgbFrame>,
    child: Option<Child>,
}

/// 视频播放器。
pub struct Player {
    ffmpeg: Option<PathBuf>,
    video: Option<PathBuf>,
    meta: Option<VideoMeta>,
    size: (u32, u32),
    session: Option<Session>,
    playing: bool,
    speed: f64,
    position: f64,
    duration: f64,
    current: Option<RgbFrame>,
    pending: f64,
    consumed: u64,
    stats_mark: u64,
    finished: bool,
}

impl Default for Player {
    fn default() -> Self {
        Self::new()
    }
}

impl Player {
    /// 创建空播放器。
    pub fn new() -> Self {
        Self {
            ffmpeg: None,
            video: None,
            meta: None,
            size: (0, 0),
            session: None,
            playing: false,
            speed: 1.0,
            position: 0.0,
            duration: 0.0,
            current: None,
            pending: 0.0,
            consumed: 0,
            stats_mark: 0,
            finished: false,
        }
    }

    /// 载入视频并按档位启动解码会话，返回视频元信息。
    pub fn load(
        &mut self,
        ffmpeg: &Path,
        video: &Path,
        preset: DisplayPreset,
    ) -> Result<VideoMeta> {
        self.stop_session();
        let meta = probe(ffmpeg, video)?;
        let size = target_size(preset, &meta);
        log::info!(
            "载入视频 {} 档位 {} 目标尺寸 {}x{}",
            video.display(),
            preset.label(),
            size.0,
            size.1
        );

        self.ffmpeg = Some(ffmpeg.to_path_buf());
        self.video = Some(video.to_path_buf());
        self.meta = Some(meta);
        self.size = size;
        self.duration = meta.duration;
        self.position = 0.0;
        self.current = None;
        self.pending = 0.0;
        self.consumed = 0;
        self.stats_mark = 0;
        self.playing = false;
        self.finished = false;

        self.start_session(0.0)?;
        Ok(meta)
    }

    /// 开始播放（不重启解码进程）。
    pub fn play(&mut self) {
        if self.finished {
            if let Err(e) = self.restart() {
                log::error!("播放结束后重启失败: {e:#}");
                return;
            }
        }
        self.playing = true;
        log::info!("播放 speed={:.2} position={:.3}", self.speed, self.position);
    }

    /// 暂停（不终止解码进程，进程保持运行以便快速恢复）。
    pub fn pause(&mut self) {
        self.playing = false;
        log::info!("暂停 position={:.3}", self.position);
    }

    /// 切换播放/暂停状态。
    pub fn toggle_play(&mut self) {
        if self.playing {
            self.pause();
        } else {
            self.play();
        }
    }

    /// 设置倍速，非正数或非法值回退到 1.0。
    pub fn set_speed(&mut self, speed: f64) {
        let speed = if speed.is_finite() && speed > 0.0 {
            speed
        } else {
            1.0
        };
        log::info!("倍速切换为 {:.2}", speed);
        self.speed = speed;
    }

    /// 当前倍速。
    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// 是否处于播放状态。
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// 当前播放位置（秒）。
    pub fn position(&self) -> f64 {
        self.position
    }

    /// 视频总时长（秒）。
    pub fn duration(&self) -> f64 {
        self.duration
    }

    /// 跳转到指定时间：重启解码会话。
    pub fn seek(&mut self, time: f64) {
        let target = time.max(0.0);
        log::info!("seek 到 {:.3}s", target);
        self.stop_session();
        self.position = target;
        self.pending = 0.0;
        self.finished = false;
        if let Err(e) = self.start_session(target) {
            log::error!("seek 重建解码会话失败: {e:#}");
            self.playing = false;
        }
    }

    /// 推进播放时钟并返回本帧应当显示的最新画面。
    ///
    /// 暂停时直接返回 None（保持上一帧）；帧用尽同样返回 None。
    pub fn tick(&mut self, dt: f64) -> Option<RgbFrame> {
        if !self.playing {
            return None;
        }
        let dt = dt.clamp(0.0, 1.0);
        self.position += dt * self.speed;
        self.pending += dt * self.speed * FPS;

        let budget = self.pending.floor().max(0.0) as usize;
        let mut latest = None;
        let mut taken = 0usize;
        let mut disconnected = false;
        if budget > 0 {
            for _ in 0..budget {
                let result = match self.session.as_ref() {
                    Some(s) => s.rx.try_recv(),
                    None => break,
                };
                match result {
                    Ok(frame) => {
                        taken += 1;
                        latest = Some(frame);
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            self.pending -= taken as f64;
        }

        if let Some(frame) = latest {
            self.consumed += 1;
            self.stats_mark += 1;
            if self.stats_mark.is_multiple_of(300) {
                log::info!(
                    "已消费 {} 帧 position={:.3}s speed={:.2}",
                    self.consumed,
                    self.position,
                    self.speed
                );
            }
            self.current = Some(frame.clone());
            if disconnected {
                self.mark_finished();
            }
            return Some(frame);
        }

        if disconnected {
            self.mark_finished();
        }
        None
    }

    /// 取一帧用于首帧显示，不推进播放位置。
    ///
    /// 从当前解码会话阻塞等待一帧（超时上限 3 秒），写入 `current` 后返回；
    /// 不修改 `position`，也不改变 `playing`。
    pub fn preroll(&mut self) -> Option<RgbFrame> {
        let frame = {
            let session = self.session.as_ref()?;
            match session.rx.recv_timeout(PREROLL_TIMEOUT) {
                Ok(frame) => frame,
                Err(e) => {
                    log::warn!("预取首帧失败：{e}");
                    return None;
                }
            }
        };
        self.current = Some(frame.clone());
        log::info!(
            "预取首帧成功 {}x{} position={:.3} playing={}",
            frame.width,
            frame.height,
            self.position,
            self.playing
        );
        Some(frame)
    }

    /// 非阻塞取一帧（暂停状态下用于 seek 后刷新画面）。
    ///
    /// 帧未就绪时返回 `None`，不阻塞 UI；取到的帧同时写入 `current`。
    pub fn poll_frame(&mut self) -> Option<RgbFrame> {
        let frame = {
            let session = self.session.as_ref()?;
            match session.rx.try_recv() {
                Ok(frame) => frame,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    // 解码已结束，不会再有新帧。
                    self.mark_finished();
                    log::info!("取帧时解码已结束 position={:.3}", self.position);
                    return None;
                }
            }
        };
        self.current = Some(frame.clone());
        log::info!(
            "已取到新画面 {}x{} position={:.3}",
            frame.width,
            frame.height,
            self.position
        );
        Some(frame)
    }

    /// 最近一次已显示的画面。
    pub fn current_frame(&self) -> Option<&RgbFrame> {
        self.current.as_ref()
    }

    /// 视频元信息。
    pub fn meta(&self) -> Option<&VideoMeta> {
        self.meta.as_ref()
    }

    /// 解码帧尺寸。
    pub fn frame_size(&self) -> (u32, u32) {
        self.size
    }

    /// 是否已播放到结尾。
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// 结束标记：位置归到时长并停止播放。
    fn mark_finished(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.position = self.duration;
        self.playing = false;
        log::info!(
            "解码结束 position={:.3}s duration={:.3}s 共消费 {} 帧",
            self.position,
            self.duration,
            self.consumed
        );
    }

    /// 从头重放。
    fn restart(&mut self) -> Result<()> {
        self.stop_session();
        self.position = 0.0;
        self.pending = 0.0;
        self.finished = false;
        self.start_session(0.0)
    }

    /// 启动解码进程与读取线程。
    fn start_session(&mut self, start: f64) -> Result<()> {
        let (ffmpeg, video) = match (&self.ffmpeg, &self.video) {
            (Some(f), Some(v)) => (f.clone(), v.clone()),
            _ => return Err(anyhow!("播放器尚未载入视频")),
        };
        let (w, h) = self.size;
        if w == 0 || h == 0 {
            return Err(anyhow!("解码尺寸非法: {w}x{h}"));
        }

        let mut command = Command::new(&ffmpeg);
        command
            .arg("-hide_banner")
            .arg("-loglevel")
            .arg("error")
            .arg("-ss")
            .arg(format!("{start:.3}"))
            .arg("-i")
            .arg(&video)
            .arg("-an")
            .arg("-sn")
            .arg("-dn")
            .arg("-vf")
            .arg(format!("scale={w}:{h},fps=30"))
            .arg("-pix_fmt")
            .arg("rgb24")
            .arg("-f")
            .arg("rawvideo")
            .arg("-")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        log::info!("启动 ffmpeg: -ss {start:.3} -vf scale={w}:{h},fps=30");
        let mut child = command
            .spawn()
            .with_context(|| format!("启动 ffmpeg 失败: {}", ffmpeg.display()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("ffmpeg stdout 不可用"))?;
        let stderr = child.stderr.take();

        let (tx, rx) = sync_channel::<RgbFrame>(FRAME_QUEUE_CAPACITY);
        let frame_bytes = (w as usize) * (h as usize) * 3;
        thread::spawn(move || read_frames(stdout, tx, frame_bytes, w, h));
        if let Some(stderr) = stderr {
            thread::spawn(move || read_stderr(stderr));
        }

        self.session = Some(Session {
            rx,
            child: Some(child),
        });
        Ok(())
    }

    /// 终止当前解码进程并丢弃会话。
    fn stop_session(&mut self) {
        let Some(mut session) = self.session.take() else {
            return;
        };
        if let Some(mut child) = session.child.take() {
            let _ = child.kill();
            let status = child.wait();
            log::info!("ffmpeg 进程已退出: {status:?}");
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop_session();
    }
}

/// 读取线程：按 W*H*3 字节切帧并写入有界通道。
fn read_frames(
    mut stdout: ChildStdout,
    tx: SyncSender<RgbFrame>,
    frame_bytes: usize,
    w: u32,
    h: u32,
) {
    let mut count: u64 = 0;
    loop {
        let mut pixels = vec![0u8; frame_bytes];
        match stdout.read_exact(&mut pixels) {
            Ok(()) => {
                count += 1;
                let frame = RgbFrame {
                    width: w,
                    height: h,
                    pixels,
                };
                if tx.send(frame).is_err() {
                    log::info!("帧通道已关闭，读取线程退出（已读 {count} 帧）");
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                log::info!("ffmpeg stdout 结束，共读取 {count} 帧");
                break;
            }
            Err(e) => {
                log::error!("读取 ffmpeg stdout 失败: {e}");
                break;
            }
        }
    }
    drop(tx);
}

/// stderr 收集线程：进程结束后输出日志片段。
fn read_stderr(mut stderr: ChildStderr) {
    let mut buffer = Vec::new();
    if let Err(e) = stderr.read_to_end(&mut buffer) {
        log::warn!("读取 ffmpeg stderr 失败: {e}");
        return;
    }
    let text = String::from_utf8_lossy(&buffer);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        log::info!("ffmpeg 进程结束，stderr 为空");
    } else {
        log::info!(
            "ffmpeg stderr: {}",
            trimmed.chars().take(400).collect::<String>()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_state_is_idle() {
        let mut player = Player::new();
        assert!(!player.is_playing());
        assert_eq!(player.position(), 0.0);
        assert_eq!(player.duration(), 0.0);
        assert_eq!(player.speed(), 1.0);
        assert!(player.current_frame().is_none());
        assert!(player.tick(0.016).is_none());
    }

    #[test]
    fn speed_guard_rejects_invalid() {
        let mut player = Player::new();
        player.set_speed(2.0);
        assert_eq!(player.speed(), 2.0);
        player.set_speed(0.0);
        assert_eq!(player.speed(), 1.0);
        player.set_speed(f64::NAN);
        assert_eq!(player.speed(), 1.0);
    }

    #[test]
    fn frame_byte_len_matches_pixels() {
        let frame = RgbFrame {
            width: 4,
            height: 2,
            pixels: vec![0; 4 * 2 * 3],
        };
        assert_eq!(frame.byte_len(), frame.pixels.len());
    }

    #[test]
    fn preroll_without_session_keeps_idle_state() {
        let mut player = Player::new();
        assert!(player.preroll().is_none());
        assert_eq!(player.position(), 0.0);
        assert!(!player.is_playing());
    }
}
