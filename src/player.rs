//! 播放引擎：ffmpeg 解码子进程 + 有界帧通道 + 挂钟时钟。
//!
//! 两条解码路径：
//! - **流式会话**：连续解码一整段，供播放使用；
//! - **取帧服务**：后台按需解码"某一时刻的单帧"，供拖动播放头时刷新画面。
//!
//! 拖动播放头时不再反复重启流式会话（重启一帧要上百毫秒，必然来不及），
//! 而是把"要哪一时刻的画面"投递给取帧服务，由它取最新的一次请求来解码。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};

use crate::ffmpeg::{probe, target_size, VideoMeta};
use crate::settings::DisplayPreset;

/// 解码帧率，与 ffmpeg 的 fps=30 滤镜保持一致。
pub const FPS: f64 = 30.0;

/// 帧缓冲容量；写满后读取线程阻塞，ffmpeg 写端随之阻塞，暂停时不丢帧。
pub const FRAME_QUEUE_CAPACITY: usize = 4;

/// 预取首帧的等待上限。
const PREROLL_TIMEOUT: Duration = Duration::from_secs(3);

/// 取帧时单次读取的字节数；用于在读帧途中及时发现请求已过期。
const SCRUB_READ_CHUNK: usize = 64 * 1024;

/// seek 日志的最小间隔（毫秒）；拖动时逐帧 seek，只按此间隔记一条 info。
const SEEK_LOG_INTERVAL_MS: u64 = 250;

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

/// 取帧请求：目标时刻 + 世代号。
#[derive(Debug, Clone, Copy)]
struct ScrubRequest {
    /// 世代号：每次请求 +1，越大越新。
    generation: u64,
    /// 目标时刻（秒）。
    time: f64,
}

/// 取帧结果：世代号 + 时刻 + 画面。
#[derive(Debug)]
struct ScrubResult {
    /// 产生该帧的世代号。
    generation: u64,
    /// 该帧对应的时刻（秒）。
    time: f64,
    /// 解码出的画面。
    frame: RgbFrame,
}

/// 取帧服务的共享状态：最新一次请求。
#[derive(Debug, Default)]
struct ScrubState {
    /// 最新世代号。
    generation: u64,
    /// 最新目标时刻（秒）。
    time: f64,
}

/// 取帧子进程的共享槽：worker 写入，退出时可被外部取走并结束，避免留下孤儿进程。
type ChildSlot = Arc<Mutex<Option<Child>>>;

/// 取帧子进程守卫：作用域结束时确保进程被结束。
struct ChildGuard {
    /// 共享进程槽。
    slot: ChildSlot,
}

impl ChildGuard {
    /// 把子进程登记到共享槽。
    fn new(slot: &ChildSlot, child: Child) -> Self {
        if let Ok(mut s) = slot.lock() {
            *s = Some(child);
        }
        Self {
            slot: Arc::clone(slot),
        }
    }

    /// 结束进程（kill + wait）；可重复调用。
    fn kill(&self) {
        if let Ok(mut s) = self.slot.lock() {
            if let Some(mut child) = s.take() {
                let _ = child.kill();
                let status = child.wait();
                log::info!("取帧 ffmpeg 进程已退出: {status:?}");
            }
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

/// 取帧服务：后台线程按需解码"某一时刻的单帧"。
///
/// 拖动播放头时每帧都可能来一次请求，服务只保留**最新**的那次，
/// 解码出的画面按到达顺序回传，保证画面始终朝着指针位置前进。
pub struct Scrub {
    /// 请求通道（界面 → worker）。
    tx: Sender<ScrubRequest>,
    /// 结果通道（worker → 界面）。
    rx: Receiver<ScrubResult>,
    /// 最新请求状态。
    latest: Arc<Mutex<ScrubState>>,
    /// 停止标志：置位后 worker 结束当前解码并退出。
    stop: Arc<AtomicBool>,
    /// worker 线程句柄。
    handle: Option<thread::JoinHandle<()>>,
}

impl Scrub {
    /// 启动取帧服务。
    fn start(ffmpeg: PathBuf, video: PathBuf, size: (u32, u32)) -> Self {
        let (req_tx, req_rx) = channel::<ScrubRequest>();
        let (res_tx, res_rx) = channel::<ScrubResult>();
        let latest = Arc::new(Mutex::new(ScrubState::default()));
        let stop = Arc::new(AtomicBool::new(false));

        let worker_latest = Arc::clone(&latest);
        let worker_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            scrub_worker(
                ffmpeg,
                video,
                size,
                req_rx,
                res_tx,
                worker_latest,
                worker_stop,
            );
        });
        log::info!("取帧服务已启动 {}x{}", size.0, size.1);

        Self {
            tx: req_tx,
            rx: res_rx,
            latest,
            stop,
            handle: Some(handle),
        }
    }

    /// 请求某一时刻的画面；返回本次请求的世代号。
    fn request(&self, time: f64) -> u64 {
        let generation = match self.latest.lock() {
            Ok(mut state) => {
                state.generation += 1;
                state.time = time;
                state.generation
            }
            Err(e) => {
                log::warn!("取帧状态锁损坏: {e}");
                return 0;
            }
        };
        let req = ScrubRequest { generation, time };
        // 通道无界，发送不会阻塞；失败只可能是接收端已退出。
        if self.tx.send(req).is_err() {
            log::warn!("取帧服务已退出，忽略请求 {:.3}s", time);
            return 0;
        }
        log::debug!("取帧请求 {:.3}s（世代 {}）", time, generation);
        generation
    }

    /// 最新请求的世代号。
    fn latest_generation(&self) -> u64 {
        self.latest.lock().map(|s| s.generation).unwrap_or(0)
    }

    /// 非阻塞取一帧结果。
    fn poll(&self) -> Option<ScrubResult> {
        match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => None,
        }
    }

    /// 停止服务并结束可能仍在运行的取帧进程。
    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // 请求通道随 self 释放，worker 的 recv 返回 Err 后自行退出。
        if let Some(handle) = self.handle.take() {
            // 不 join：worker 正在阻塞读帧时无法立即退出，join 会拖慢界面。
            drop(handle);
        }
        log::info!("取帧服务已停止");
    }
}

impl Drop for Scrub {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 取帧线程：只解码最新请求，回传按到达顺序排列的画面。
fn scrub_worker(
    ffmpeg: PathBuf,
    video: PathBuf,
    size: (u32, u32),
    req_rx: Receiver<ScrubRequest>,
    res_tx: Sender<ScrubResult>,
    latest: Arc<Mutex<ScrubState>>,
    stop: Arc<AtomicBool>,
) {
    let child_slot: ChildSlot = Arc::new(Mutex::new(None));
    let (w, h) = size;
    while let Ok(mut req) = req_rx.recv() {
        // 只保留最新请求：拖动时排空队列，避免逐个解码已经过期的位置。
        while let Ok(newer) = req_rx.try_recv() {
            req = newer;
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }

        let Some(frame) = decode_one_frame(&ffmpeg, &video, req.time, w, h, &child_slot, &stop)
        else {
            continue;
        };

        // 回传时若已有更新的请求，本次画面略滞后但仍是"沿着指针方向"的一帧，
        // 照常送出才能让画面在拖动过程中持续刷新。
        let newest = latest
            .lock()
            .map(|s| s.generation)
            .unwrap_or(req.generation);
        if newest != req.generation {
            log::debug!(
                "取帧画面 {:.3}s（世代 {}）略滞后于最新请求（世代 {}）",
                req.time,
                req.generation,
                newest
            );
        }
        if res_tx
            .send(ScrubResult {
                generation: req.generation,
                time: req.time,
                frame,
            })
            .is_err()
        {
            break;
        }
    }
    // 退出前结束可能仍在跑的取帧进程。
    if let Ok(mut slot) = child_slot.lock() {
        if let Some(mut child) = slot.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    log::info!("取帧线程退出");
}

/// 解码指定时刻的单帧；失败返回 None。
///
/// 用 `-ss`（输入端定位）+ `-frames:v 1`（只要一帧就退出），
/// 比流式会话快得多，拖动时才能跟上指针。
fn decode_one_frame(
    ffmpeg: &Path,
    video: &Path,
    time: f64,
    w: u32,
    h: u32,
    child_slot: &ChildSlot,
    stop: &AtomicBool,
) -> Option<RgbFrame> {
    let mut command = Command::new(ffmpeg);
    command
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-ss")
        .arg(format!("{time:.3}"))
        .arg("-i")
        .arg(video)
        .arg("-an")
        .arg("-sn")
        .arg("-dn")
        .arg("-frames:v")
        .arg("1")
        .arg("-vf")
        .arg(format!("scale={w}:{h}"))
        .arg("-pix_fmt")
        .arg("rgb24")
        .arg("-f")
        .arg("rawvideo")
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    log::debug!("启动取帧 ffmpeg: -ss {time:.3} -vf scale={w}:{h} -frames:v 1");
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            log::error!("启动取帧 ffmpeg 失败: {e}");
            return None;
        }
    };
    let mut stdout = child.stdout.take()?;
    let stderr = child.stderr.take();
    let guard = ChildGuard::new(child_slot, child);

    let frame_bytes = (w as usize) * (h as usize) * 3;
    let mut pixels = vec![0u8; frame_bytes];
    let mut read = 0usize;
    while read < frame_bytes {
        // 服务已停止时立刻放弃，避免拖住退出流程。
        if stop.load(Ordering::Relaxed) {
            log::debug!("取帧服务已停止，放弃 {:.3}s 的解码", time);
            return None;
        }
        let end = (read + SCRUB_READ_CHUNK).min(frame_bytes);
        match stdout.read(&mut pixels[read..end]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(e) => {
                log::warn!("读取单帧失败（{:.3}s）: {e}", time);
                break;
            }
        }
    }

    if let Some(mut stderr) = stderr {
        read_stderr_nowait(&mut stderr);
    }
    drop(guard);

    if read < frame_bytes {
        log::warn!(
            "单帧解码不完整：{}/{} 字节（{:.3}s）",
            read,
            frame_bytes,
            time
        );
        return None;
    }
    log::debug!("已取到 {:.3}s 的画面 {}x{}", time, w, h);
    Some(RgbFrame {
        width: w,
        height: h,
        pixels,
    })
}

/// 视频播放器。
pub struct Player {
    ffmpeg: Option<PathBuf>,
    video: Option<PathBuf>,
    meta: Option<VideoMeta>,
    size: (u32, u32),
    session: Option<Session>,
    /// 取帧服务：拖动播放头时按需取单帧，避免反复重启流式解码。
    scrub: Option<Scrub>,
    /// 流式会话的位置是否已失效（seek 之后为 true，播放前需重建）。
    session_stale: bool,
    playing: bool,
    speed: f64,
    position: f64,
    duration: f64,
    current: Option<RgbFrame>,
    pending: f64,
    consumed: u64,
    stats_mark: u64,
    finished: bool,
    /// 上一次记 seek 日志的时刻（拖动时逐帧 seek，日志按间隔限流）。
    last_seek_log: Option<Instant>,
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
            scrub: None,
            session_stale: false,
            playing: false,
            speed: 1.0,
            position: 0.0,
            duration: 0.0,
            current: None,
            pending: 0.0,
            consumed: 0,
            stats_mark: 0,
            finished: false,
            last_seek_log: None,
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
        self.stop_scrub();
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
        self.session_stale = false;
        self.last_seek_log = None;

        // 取帧服务独立于流式会话：拖动播放头时它负责把画面送到界面上。
        self.scrub = Some(Scrub::start(
            ffmpeg.to_path_buf(),
            video.to_path_buf(),
            size,
        ));

        self.start_session(0.0)?;
        Ok(meta)
    }

    /// 开始播放（必要时按当前位置重建解码会话）。
    pub fn play(&mut self) {
        if self.finished {
            if let Err(e) = self.restart() {
                log::error!("播放结束后重启失败: {e:#}");
                return;
            }
        }
        // seek 之后流式会话的位置已失效：此时才重建，避免拖动过程中反复起进程。
        if self.session.is_none() || self.session_stale {
            match self.start_session(self.position) {
                Ok(()) => self.session_stale = false,
                Err(e) => {
                    log::error!("重建解码会话失败: {e:#}");
                    self.playing = false;
                    return;
                }
            }
        }
        self.playing = true;
        log::info!("播放 speed={:.2} position={:.3}", self.speed, self.position);
    }

    /// 暂停（不终止解码进程，进程保持运行以便快速恢复）。
    pub fn pause(&mut self) {
        // 已经是暂停状态时不重复记日志：拖动播放头会逐帧调用暂停。
        if !self.playing {
            return;
        }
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

    /// 跳转到指定时间：立即移动播放指针，并后台取该时刻的画面。
    ///
    /// 不重启流式会话：拖动播放头时每帧都会 seek，重启进程必然来不及，
    /// 画面反而永远停在旧位置。流式会话在下次播放时按当前位置重建。
    pub fn seek(&mut self, time: f64) {
        let target = time.max(0.0);
        let now = Instant::now();
        let log_it = self.last_seek_log.is_none_or(|last| {
            now.duration_since(last).as_millis() >= SEEK_LOG_INTERVAL_MS as u128
        });
        if log_it {
            log::info!("seek 到 {:.3}s", target);
            self.last_seek_log = Some(now);
        } else {
            log::debug!("seek 到 {:.3}s", target);
        }
        self.position = target;
        self.pending = 0.0;
        self.finished = false;
        // 流式会话的位置已失效，播放时再重建。
        self.session_stale = true;
        // 画面交给后台取帧服务：它只保留最新请求，拖动时不会越拖越落后。
        if let Some(scrub) = self.scrub.as_ref() {
            scrub.request(target);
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
    /// 帧未就绪时返回 `None`，不阻塞界面；取到的帧同时写入 `current`。
    /// 返回值带世代号：界面据此判断画面是否已经跟到最新请求的位置。
    pub fn poll_scrub_frame(&mut self) -> Option<(u64, RgbFrame)> {
        let scrub = self.scrub.as_ref()?;
        let result = scrub.poll()?;
        let generation = result.generation;
        let time = result.time;
        self.current = Some(result.frame.clone());
        log::info!(
            "已取到新画面 {}x{} position={:.3} 世代 {}",
            result.frame.width,
            result.frame.height,
            time,
            generation
        );
        Some((generation, result.frame))
    }

    /// 最新一次取帧请求的世代号。
    pub fn latest_scrub_generation(&self) -> u64 {
        self.scrub
            .as_ref()
            .map(|s| s.latest_generation())
            .unwrap_or(0)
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
            // kill 之后把 wait 交给后台线程：界面线程不能被进程回收拖住。
            thread::spawn(move || {
                let _ = child.kill();
                let status = child.wait();
                log::info!("ffmpeg 进程已退出: {status:?}");
            });
        }
    }

    /// 停止取帧服务。
    fn stop_scrub(&mut self) {
        if let Some(mut scrub) = self.scrub.take() {
            scrub.shutdown();
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop_session();
        self.stop_scrub();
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

/// 读取并记录 stderr 内容（取帧用：进程已结束，直接读干净）。
fn read_stderr_nowait(stderr: &mut ChildStderr) {
    let mut buffer = Vec::new();
    if let Err(e) = stderr.read_to_end(&mut buffer) {
        log::warn!("读取 ffmpeg stderr 失败: {e}");
        return;
    }
    let text = String::from_utf8_lossy(&buffer);
    let trimmed = text.trim();
    if !trimmed.is_empty() {
        log::warn!(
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

    #[test]
    fn seek_without_video_moves_position_only() {
        let mut player = Player::new();
        player.seek(3.5);
        assert_eq!(player.position(), 3.5);
        // 没有取帧服务时不应崩溃，且不应有画面可取。
        assert!(player.poll_scrub_frame().is_none());
    }

    #[test]
    fn seek_clamps_negative_position() {
        let mut player = Player::new();
        player.seek(-2.0);
        assert_eq!(player.position(), 0.0);
    }

    #[test]
    fn pause_is_idempotent_and_keeps_position() {
        let mut player = Player::new();
        player.seek(2.0);
        player.pause();
        player.pause();
        assert!(!player.is_playing());
        assert_eq!(player.position(), 2.0);
    }
}
