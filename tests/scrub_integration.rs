//! 播放引擎集成测试：用真实 ffmpeg 验证"拖动播放头时画面跟随指针"。
//!
//! 测试视频由 ffmpeg 现场生成：每个整秒对应一个纯色，颜色强度编码了秒数，
//! 因此只要比对取回画面的红通道，就能判断画面是不是停在了指针所在的位置。
//!
//! 环境里没有 ffmpeg 时这些用例自动跳过，不让 CI 因此变红。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use video_annotator::player::Player;
use video_annotator::settings::DisplayPreset;

/// 测试视频时长（秒）。
const VIDEO_SECONDS: u32 = 6;
/// 测试视频边长（像素）。
const VIDEO_SIZE: u32 = 64;
/// 每秒对应的红通道增量（与生成命令里的 geq 表达式一致）。
const RED_PER_SECOND: u8 = 20;

/// 查找可用的 ffmpeg；找不到返回 None（用例跳过）。
fn find_ffmpeg() -> Option<PathBuf> {
    // 随包 ffmpeg：target 目录旁的 assets。
    let bundled = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("ffmpeg")
        .join("windows-x64")
        .join("ffmpeg.exe");
    if bundled.is_file() {
        return Some(bundled);
    }
    let which = Command::new("where").arg("ffmpeg").output().ok()?;
    let first = String::from_utf8_lossy(&which.stdout)
        .lines()
        .next()?
        .trim()
        .to_string();
    if first.is_empty() {
        None
    } else {
        Some(PathBuf::from(first))
    }
}

/// 生成测试视频：每秒一个纯色，红通道 = 秒数 * RED_PER_SECOND。
fn make_test_video(ffmpeg: &Path, dir: &Path) -> Option<PathBuf> {
    let out = dir.join("scrub_probe.mkv");
    let source = format!("color=c=black:s={VIDEO_SIZE}x{VIDEO_SIZE}:r=5:d={VIDEO_SECONDS}");
    let filter = "geq=r='floor(T)*40':g='0':b='0'";
    let status = Command::new(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error"])
        .args(["-f", "lavfi", "-i"])
        .arg(&source)
        .args(["-vf"])
        .arg(filter)
        .args(["-c:v", "ffv1", "-y"])
        .arg(&out)
        .status()
        .ok()?;
    if status.success() && out.is_file() {
        Some(out)
    } else {
        None
    }
}

/// 等待取帧线程回传画面，超时返回 None。
fn wait_frame(player: &mut Player, timeout: Duration) -> Option<(u64, video_annotator::RgbFrame)> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(result) = player.poll_scrub_frame() {
            return Some(result);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

/// 画面首像素的红通道。
fn red_of(frame: &video_annotator::RgbFrame) -> u8 {
    frame.pixels[0]
}

#[test]
fn seek_returns_the_frame_of_the_requested_time() {
    let Some(ffmpeg) = find_ffmpeg() else {
        eprintln!("跳过：环境中没有 ffmpeg");
        return;
    };
    let dir = std::env::temp_dir().join("video_annotator_scrub_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("创建临时目录失败");
    let Some(video) = make_test_video(&ffmpeg, &dir) else {
        eprintln!("跳过：无法用 ffmpeg 生成测试视频");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };

    let mut player = Player::new();
    player
        .load(&ffmpeg, &video, DisplayPreset::Full)
        .expect("载入测试视频失败");

    // 依次定位到不同时刻：每一帧都必须来自请求的位置。
    for &(target, expect_red) in &[
        (0.5f64, 0u8),
        (2.5, 2 * RED_PER_SECOND),
        (4.5, 4 * RED_PER_SECOND),
    ] {
        player.seek(target);
        let (generation, frame) = wait_frame(&mut player, Duration::from_secs(10))
            .unwrap_or_else(|| panic!("定位到 {target}s 后没有取到画面"));
        assert_eq!(
            generation,
            player.latest_scrub_generation(),
            "取到的不是最新一代画面"
        );
        assert_eq!(
            red_of(&frame),
            expect_red,
            "定位到 {target}s 拿到的却是第 {} 秒的画面",
            red_of(&frame) as u32 / RED_PER_SECOND as u32
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn repeated_seeks_always_end_on_the_latest_position() {
    let Some(ffmpeg) = find_ffmpeg() else {
        eprintln!("跳过：环境中没有 ffmpeg");
        return;
    };
    let dir = std::env::temp_dir().join("video_annotator_scrub_drag_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("创建临时目录失败");
    let Some(video) = make_test_video(&ffmpeg, &dir) else {
        eprintln!("跳过：无法用 ffmpeg 生成测试视频");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };

    let mut player = Player::new();
    player
        .load(&ffmpeg, &video, DisplayPreset::Full)
        .expect("载入测试视频失败");

    // 模拟拖动：连续请求多个位置，最后一个才是松手时的落点。
    for target in [0.5f64, 1.5, 2.5, 3.5] {
        player.seek(target);
    }
    // 等待画面追到最新位置。
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut landed = None;
    while Instant::now() < deadline {
        if let Some((generation, frame)) = player.poll_scrub_frame() {
            if generation == player.latest_scrub_generation() {
                landed = Some(red_of(&frame));
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let landed = landed.unwrap_or_else(|| panic!("拖动结束没有取到落点画面"));
    assert_eq!(
        landed,
        3 * RED_PER_SECOND,
        "拖动结束后画面停在第 {} 秒，而不是落点",
        landed as u32 / RED_PER_SECOND as u32
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn picture_advances_while_the_pointer_moves() {
    let Some(ffmpeg) = find_ffmpeg() else {
        eprintln!("跳过：环境中没有 ffmpeg");
        return;
    };
    let dir = std::env::temp_dir().join("video_annotator_scrub_follow_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("创建临时目录失败");
    let Some(video) = make_test_video(&ffmpeg, &dir) else {
        eprintln!("跳过：无法用 ffmpeg 生成测试视频");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };

    let mut player = Player::new();
    player
        .load(&ffmpeg, &video, DisplayPreset::Full)
        .expect("载入测试视频失败");

    // 按真实拖动的节奏推进指针：每次移动后留出解码时间。
    let mut seen: Vec<u8> = Vec::new();
    for step in 0..4u8 {
        player.seek(step as f64 + 0.5);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some((generation, frame)) = player.poll_scrub_frame() {
                if generation == player.latest_scrub_generation() {
                    seen.push(red_of(&frame));
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    // 画面要随着指针一格一格往前推进，而不是一直停在原地。
    assert!(
        seen.len() >= 3,
        "拖动过程中画面没有持续刷新，取到的帧数：{}",
        seen.len()
    );
    for pair in seen.windows(2) {
        assert!(pair[1] >= pair[0], "画面没有跟着指针往前走：{seen:?}");
    }
    assert_eq!(
        seen.last().copied(),
        Some(3 * RED_PER_SECOND),
        "最终画面没有停在指针所在的位置：{seen:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
