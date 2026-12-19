//! 主界面装配层：菜单栏、视频显示、控制条、时间轴、文件浏览与设置窗口。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{
    Align2, Color32, ColorImage, Context, FontData, FontDefinitions, FontFamily, FontId, Rect,
    Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2, ViewportCommand,
};

use crate::annotation::{min_interval_len, Annotation, Interval};
use crate::ffmpeg;
use crate::player::{Player, RgbFrame};
use crate::settings::{
    clamp_snap_distance_px, DisplayPreset, Settings, SNAP_DISTANCE_PX_DEFAULT,
    SNAP_DISTANCE_PX_RANGE,
};
use crate::timeline::{Timeline, TimelineResponse};

/// 可识别的视频扩展名（小写，不含点）。
pub const VIDEO_EXTS: [&str; 10] = [
    "mp4", "mkv", "avi", "mov", "flv", "webm", "m4v", "ts", "m2ts", "wmv",
];

/// 控制条高度（点）。
const CONTROL_BAR_H: f32 = 34.0;

/// 路径输入框的固定宽度（px）；过大会把窗口撑宽且无法缩小。
const PATH_INPUT_W: f32 = 220.0;

/// 控制条按钮的固定宽高（px）；固定尺寸避免把窗口内容撑破。
const CONTROL_BTN_W: f32 = 48.0;
/// 控制条按钮的固定高度（px）。
const CONTROL_BTN_H: f32 = 24.0;
/// 控制条中播放/暂停按钮的固定宽度（px）。
const PLAY_BTN_W: f32 = 56.0;

/// 等待新画面的超时（秒），超时放弃等待，避免空转重绘。
const FRAME_WAIT_TIMEOUT: f64 = 5.0;

/// 中文字体在字体定义中的名称。
const CJK_FONT_NAME: &str = "cjk";

/// 应用主状态：播放器、标注、时间轴与各窗口状态。
pub struct VideoAnnotatorApp {
    /// 用户设置（显示档位、ffmpeg 路径、吸附距离）。
    settings: Settings,
    /// 吸附模式开关：开启后绘制时间区域时自动吸附到播放指针与节点记号。
    snap_enabled: bool,
    /// 播放引擎。
    player: Player,
    /// 标注文档。
    annotation: Annotation,
    /// 时间轴控件。
    timeline: Timeline,
    /// 当前视频路径。
    video_path: Option<PathBuf>,
    /// 已解析的 ffmpeg 可执行文件路径。
    ffmpeg: Option<PathBuf>,
    /// 最新解码帧对应的纹理。
    texture: Option<TextureHandle>,
    /// 顶部错误提示。
    error: Option<String>,
    /// 状态栏文字。
    status: String,
    /// 标注是否存在未保存修改。
    dirty: bool,
    /// 文件浏览面板状态。
    browser: FileBrowser,
    /// 设置窗口状态。
    settings_ui: SettingsUi,
    /// 待确认覆盖的文件路径。
    overwrite_target: Option<PathBuf>,
    /// 启动后自动打开的视频（调试用）。
    auto_open: Option<PathBuf>,
    /// 首帧渲染后是否退出（调试用）。
    exit_after_first_frame: bool,
    /// seek 后需要重新取帧刷新画面。
    frame_pending: bool,
    /// 等待新画面的起始时刻（用于超时保护）。
    frame_wait_start: Option<std::time::Instant>,
}

impl VideoAnnotatorApp {
    /// 创建应用实例。
    pub fn new(settings: Settings, auto_open: Option<PathBuf>) -> Self {
        let ffmpeg = ffmpeg::resolve_ffmpeg(&settings.ffmpeg_path);
        let settings_ui = SettingsUi {
            open: false,
            preset: settings.display_preset,
            ffmpeg_path: settings.ffmpeg_path.clone(),
            snap_distance_px: settings.snap_distance_px,
        };
        // 标注区域不再可拖动上边缘：高度只由内容决定，避免视频区出现挪动黑块。
        log::info!("标注区域固定为内容高度（不可拖动上边缘），视频区域不再被整体挪动");
        Self {
            settings,
            snap_enabled: false,
            player: Player::new(),
            annotation: Annotation::new(),
            timeline: Timeline::new(),
            video_path: None,
            ffmpeg,
            texture: None,
            error: None,
            status: String::new(),
            dirty: false,
            browser: FileBrowser::new(),
            settings_ui,
            overwrite_target: None,
            auto_open,
            exit_after_first_frame: false,
            frame_pending: false,
            frame_wait_start: None,
        }
    }

    /// 标记需要重新取一帧刷新画面（seek 或重新解码后调用）。
    fn request_frame_refresh(&mut self) {
        self.frame_pending = true;
        self.frame_wait_start = Some(std::time::Instant::now());
    }

    /// 当前视频路径。
    pub fn video_path(&self) -> Option<&Path> {
        self.video_path.as_deref()
    }

    /// 打开视频：载入解码会话，并读取同目录已有的标注文件。
    fn open_video(&mut self, ctx: &Context, path: PathBuf) {
        let Some(ffmpeg) = self.ffmpeg.clone() else {
            self.error = Some("未找到 ffmpeg 可执行文件，请在 设置 中指定路径".to_string());
            log::error!("未找到 ffmpeg，无法打开视频: {}", path.display());
            return;
        };
        if self.dirty {
            log::warn!("打开新视频，丢弃未保存的标注");
        }
        match self
            .player
            .load(&ffmpeg, &path, self.settings.display_preset)
        {
            Ok(meta) => {
                log::info!(
                    "已打开视频 {}（{}x{}，{:.2}s）",
                    path.display(),
                    meta.width,
                    meta.height,
                    meta.duration
                );
                self.video_path = Some(path);
                self.texture = None;
                self.error = None;
                // 载入同目录的已有标注（.yaml 优先，其次旧版 .txt）。
                let current = self.video_path.clone().unwrap();
                let note = self.load_annotation_for(&current);
                self.dirty = false;
                self.status = format!("已打开 {}{note}", file_name_of(self.video_path.as_deref()));
                // 取一帧显示首帧，保持暂停，由用户自行按播放。
                match self.player.preroll() {
                    Some(frame) => {
                        let updated = self.update_texture(ctx, &frame);
                        log::info!(
                            "首帧已就绪 position={:.3} playing={}",
                            self.player.position(),
                            self.player.is_playing()
                        );
                        if updated && self.exit_after_first_frame {
                            self.exit_after_first_frame = false;
                            log::info!("已渲染首帧，按调试参数退出");
                            ctx.send_viewport_cmd(ViewportCommand::Close);
                        }
                    }
                    None => {
                        log::warn!("首帧获取超时，显示空白画面");
                    }
                }
            }
            Err(e) => {
                self.error = Some(format!("打开视频失败：{e:#}"));
                log::error!("打开视频失败 {}: {e:#}", path.display());
            }
        }
    }

    /// 载入与视频同目录的标注文件：优先 `.yaml`，其次旧版 `.txt`；返回状态补充语。
    fn load_annotation_for(&mut self, video: &Path) -> String {
        let yaml_path = annotation_path(video);
        let legacy_path = legacy_annotation_path(video);
        let mut note = String::new();
        let mut loaded: Option<Annotation> = None;

        if yaml_path.exists() {
            match fs::read_to_string(&yaml_path) {
                Ok(text) => match Annotation::from_yaml(&text) {
                    Ok(ann) => {
                        log::info!(
                            "已载入 YAML 标注 {}（车道 {} 条）",
                            yaml_path.display(),
                            ann.lanes.len()
                        );
                        note = format!("，已载入标注 {}", file_name_of(Some(&yaml_path)));
                        loaded = Some(ann);
                    }
                    Err(e) => {
                        self.error =
                            Some(format!("解析标注文件失败（{}）：{e}", yaml_path.display()));
                        log::error!("解析 YAML 标注失败 {}: {e}", yaml_path.display());
                    }
                },
                Err(e) => {
                    self.error = Some(format!("读取标注文件失败（{}）：{e}", yaml_path.display()));
                    log::error!("读取标注文件失败 {}: {e}", yaml_path.display());
                }
            }
        } else if legacy_path.exists() {
            match fs::read_to_string(&legacy_path) {
                Ok(text) => match Annotation::from_legacy_text(&text) {
                    Ok(ann) => {
                        log::info!(
                            "已载入旧版 .txt 标注 {}（车道 {} 条）",
                            legacy_path.display(),
                            ann.lanes.len()
                        );
                        note = "，已载入旧版 .txt 标注（保存后将写为 .yaml）".to_string();
                        loaded = Some(ann);
                    }
                    Err(e) => {
                        self.error = Some(format!(
                            "解析旧版标注失败（{}）：{e}",
                            legacy_path.display()
                        ));
                        log::error!("解析旧版 .txt 标注失败 {}: {e}", legacy_path.display());
                    }
                },
                Err(e) => {
                    self.error = Some(format!(
                        "读取标注文件失败（{}）：{e}",
                        legacy_path.display()
                    ));
                    log::error!("读取旧版标注文件失败 {}: {e}", legacy_path.display());
                }
            }
        } else {
            log::info!("未找到标注文件，使用空标注：{}", yaml_path.display());
        }

        self.annotation = loaded.unwrap_or_default();
        // 旧文件里可能残留零长度/过短区间：撑到最小长度，撑不开的丢弃。
        let min_len = min_interval_len(self.player.duration());
        let fixed = self.annotation.sanitize(min_len);
        if fixed > 0 {
            log::info!("清洗过短区间 {} 个（最小长度 {:.3}s）", fixed, min_len);
            note.push_str(&format!("，已修正 {fixed} 个过短区间"));
        }
        // 旧的下标与节点记号已失效，必须清掉，否则会指向别的区间。
        self.timeline.clear_selection();
        self.timeline.clear_nodes();
        self.dirty = false;
        note
    }

    /// 按新档位重新载入当前视频，并尽量保留播放位置。
    fn reload_video(&mut self, preset: DisplayPreset, keep_position: f64) {
        let Some(path) = self.video_path.clone() else {
            return;
        };
        let Some(ffmpeg) = self.ffmpeg.clone() else {
            self.error = Some("未找到 ffmpeg，无法重新载入视频".to_string());
            return;
        };
        match self.player.load(&ffmpeg, &path, preset) {
            Ok(_) => {
                if keep_position > 0.0 {
                    self.player.seek(keep_position);
                }
                // 重新解码后必须取回一帧：否则画面仍是旧档位的旧纹理，
                // 会出现「档位显示 360p、画面却仍是高清」的错位。
                self.request_frame_refresh();
                log::info!("已按档位 {} 重新载入视频", preset.label());
            }
            Err(e) => {
                self.error = Some(format!("重新载入视频失败：{e:#}"));
                log::error!("重新载入视频失败: {e:#}");
            }
        }
    }

    /// 发起保存：目标已存在时先请求确认。
    fn request_save(&mut self) {
        let Some(video) = self.video_path.clone() else {
            self.error = Some("尚未打开视频，无法保存标注".to_string());
            log::warn!("未打开视频，保存被忽略");
            return;
        };
        let target = annotation_path(&video);
        if target.exists() {
            log::info!("目标文件已存在，等待确认覆盖: {}", target.display());
            self.overwrite_target = Some(target);
        } else {
            self.write_annotation(&target);
        }
    }

    /// 原子写出标注 YAML（UTF-8 无 BOM）：先写 `.tmp`，成功后 rename 覆盖目标。
    fn write_annotation(&mut self, target: &Path) {
        let stem = self
            .video_path
            .as_deref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let text = self.annotation.to_yaml(&stem);
        let tmp = temp_path_for(target);
        if let Err(e) = fs::write(&tmp, text.as_bytes()) {
            let _ = fs::remove_file(&tmp);
            self.error = Some(format!("保存失败：{e}"));
            log::error!("写入标注临时文件失败 {}: {e}", tmp.display());
            return;
        }
        if let Err(e) = fs::rename(&tmp, target) {
            // 覆盖失败时清掉临时文件，避免留下半份标注。
            let _ = fs::remove_file(&tmp);
            self.error = Some(format!("保存失败：{e}"));
            log::error!("覆盖标注文件失败 {}: {e}", target.display());
            return;
        }
        self.dirty = false;
        self.status = format!("标注已保存到 {}", target.display());
        log::info!(
            "标注已保存到 {}（YAML，车道 {} 条）",
            target.display(),
            self.annotation.lanes.len()
        );
    }

    /// 应用设置窗口的改动：落盘、必要时按新档位重载视频。
    fn apply_settings(&mut self) {
        let old_preset = self.settings.display_preset;
        let new_preset = self.settings_ui.preset;
        let new_ffmpeg = self.settings_ui.ffmpeg_path.trim().to_string();
        let new_snap = clamp_snap_distance_px(self.settings_ui.snap_distance_px);

        self.settings.display_preset = new_preset;
        self.settings.ffmpeg_path = new_ffmpeg.clone();
        self.settings.snap_distance_px = new_snap;
        match self.settings.save() {
            Ok(()) => {
                self.status = "设置已保存".to_string();
                log::info!(
                    "设置已更新：档位 {}，ffmpeg 路径 {:?}，吸附距离 {}px",
                    new_preset.label(),
                    new_ffmpeg,
                    new_snap
                );
            }
            Err(e) => {
                self.error = Some(format!("保存设置失败：{e}"));
                log::error!("保存设置失败: {e}");
            }
        }

        // ffmpeg 路径可能已改，重新解析。
        self.ffmpeg = ffmpeg::resolve_ffmpeg(&new_ffmpeg);
        if old_preset != new_preset && self.video_path.is_some() {
            let position = self.player.position();
            self.reload_video(new_preset, position);
        }
    }

    /// 处理时间轴控件返回的事件。
    fn handle_timeline_response(&mut self, response: TimelineResponse) {
        if let Some(time) = response.seek {
            if response.pause_after_seek {
                self.player.pause();
            }
            self.player.seek(time);
            // 解码会话已重建到新位置，待取回一帧刷新画面。
            self.request_frame_refresh();
            log::info!("时间轴 seek 到 {:.3}s，等待画面刷新", time);
        }
        // Delete 键由时间轴控件唯一处理，这里只同步脏标记。
        if response.delete_requested {
            self.dirty = true;
            self.status = "已删除选中区间".to_string();
            log::info!("已删除选中区间");
        }
        if response.lane_added || response.delete_requested || response.changed {
            self.dirty = true;
        }
        if response.lane_reordered {
            self.status = "已调整标注栏顺序".to_string();
            log::info!("已调整标注栏顺序");
        }
    }

    /// 处理全局快捷键。
    fn handle_shortcuts(&mut self, ctx: &Context) {
        let ctrl = egui::Modifiers::CTRL;
        if ctx.input_mut(|i| i.consume_key(ctrl, egui::Key::O)) {
            self.browser.open = true;
            self.browser.reload();
        }
        if ctx.input_mut(|i| i.consume_key(ctrl, egui::Key::S)) {
            self.request_save();
        }
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space))
            && self.video_path.is_some()
        {
            self.player.toggle_play();
        }
        // N：在当前播放位置添加节点记号。
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::N)) {
            self.add_node_mark();
        }
        // B：在当前播放位置拆分选中的时间区域。
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::B)) {
            self.split_selected_interval();
        }
    }

    /// 在当前播放位置添加节点记号（仅作视觉标记）。
    fn add_node_mark(&mut self) {
        if self.video_path.is_none() {
            self.status = "尚未打开视频，无法添加节点".to_string();
            log::warn!("未打开视频，添加节点被忽略");
            return;
        }
        let position = self.player.position();
        self.timeline.add_node(position);
        self.status = format!("已在 {:.3}s 添加节点记号", position);
        log::info!(
            "已在 {:.3}s 添加节点记号（当前共 {} 个）",
            position,
            self.timeline.nodes().len()
        );
    }

    /// 按当前播放位置拆分选中的时间区域。
    fn split_selected_interval(&mut self) {
        let Some((lane, index)) = self.timeline.selected() else {
            self.status = "未选中时间区域".to_string();
            log::warn!("拆分被忽略：未选中时间区域");
            return;
        };
        let position = self.player.position();
        let Some(interval) = self
            .annotation
            .lanes
            .get(lane)
            .and_then(|l| l.intervals.get(index))
            .copied()
        else {
            self.status = "选中的时间区域已不存在".to_string();
            log::warn!("拆分被忽略：车道 #{} 区间 #{} 不存在", lane, index);
            return;
        };
        if !pointer_inside(interval, position) {
            self.status = "播放指针不在选中区间内".to_string();
            log::warn!(
                "拆分被忽略：播放指针 {:.3}s 不在 [{:.3}, {:.3}] 内",
                position,
                interval.start,
                interval.end
            );
            return;
        }
        let min_len = min_interval_len(self.player.duration());
        if self
            .annotation
            .split_interval(lane, index, position, min_len)
        {
            self.dirty = true;
            self.status = format!("已在 {:.3}s 拆分选中区间", position);
            // 拆分后第一段仍占原下标，选中项继续指向它。
            log::info!("已拆分车道 #{} 区间 #{}，选中项仍指向第一段", lane, index);
        } else {
            self.status = "拆分失败：区间过短或位置不合适".to_string();
            log::warn!(
                "拆分失败：车道 #{} 区间 #{} 在 {:.3}s",
                lane,
                index,
                position
            );
        }
    }

    /// 把一帧解码画面写入视频纹理，返回是否更新成功。
    fn update_texture(&mut self, ctx: &Context, frame: &RgbFrame) -> bool {
        let size = [frame.width as usize, frame.height as usize];
        let expected = size[0] * size[1] * 3;
        if frame.pixels.len() != expected {
            log::warn!(
                "帧像素长度异常：期望 {}，实际 {}",
                expected,
                frame.pixels.len()
            );
            return false;
        }
        let image = ColorImage::from_rgb(size, &frame.pixels);
        match self.texture.as_mut() {
            Some(texture) => texture.set(image, TextureOptions::LINEAR),
            None => {
                self.texture = Some(ctx.load_texture("video_frame", image, TextureOptions::LINEAR));
            }
        }
        true
    }

    /// 推进播放时钟并刷新画面纹理。
    fn tick_player(&mut self, ctx: &Context) {
        if self.player.is_playing() {
            let dt = ctx.input(|i| i.stable_dt as f64).max(0.0);
            if let Some(frame) = self.player.tick(dt) {
                let updated = self.update_texture(ctx, &frame);
                if updated && self.exit_after_first_frame {
                    self.exit_after_first_frame = false;
                    log::info!("已渲染首帧，按调试参数退出");
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
            // 播放中画面持续更新，无需再补帧。
            self.frame_pending = false;
            if self.player.is_playing() {
                ctx.request_repaint();
            }
            return;
        }

        // 暂停状态：seek 之后需要把新位置的画面取回来，
        // 否则画面停留在旧位置（或旧档位的旧纹理）。
        if self.frame_pending {
            match self.player.poll_scrub_frame() {
                Some((generation, frame)) => {
                    self.update_texture(ctx, &frame);
                    if generation == self.player.latest_scrub_generation() {
                        // 画面已经跟到指针所在的位置。
                        self.frame_pending = false;
                        self.frame_wait_start = None;
                        log::info!("seek 后画面已刷新 position={:.3}", self.player.position());
                    } else {
                        // 还没跟到最新位置：先把这一帧显示出来，继续等更新的。
                        log::info!(
                            "画面已刷新但仍落后于指针，继续等待 position={:.3}",
                            self.player.position()
                        );
                        ctx.request_repaint();
                    }
                }
                None => {
                    let waited = self
                        .frame_wait_start
                        .map(|t| t.elapsed().as_secs_f64())
                        .unwrap_or(0.0);
                    if self.player.is_finished() || waited > FRAME_WAIT_TIMEOUT {
                        // 解码已结束或等待超时，放弃等待避免空转重绘。
                        self.frame_pending = false;
                        self.frame_wait_start = None;
                        log::warn!("未取到新画面（已结束或等待 {:.1}s 超时）", waited);
                    } else {
                        // 帧还没解码出来，继续等待并重绘。
                        ctx.request_repaint();
                    }
                }
            }
        }
    }

    /// 绘制顶部菜单栏。
    fn menu_bar(&mut self, ui: &mut Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("文件", |ui| {
                if ui.button("打开文件").clicked() {
                    self.browser.open = true;
                    self.browser.reload();
                    ui.close();
                }
                if ui.button("保存注释").clicked() {
                    self.request_save();
                    ui.close();
                }
                if ui.button("退出").clicked() {
                    log::info!("收到退出命令");
                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                    ui.close();
                }
                if ui.button("设置").clicked() {
                    self.settings_ui.open = true;
                    self.settings_ui.preset = self.settings.display_preset;
                    self.settings_ui.ffmpeg_path = self.settings.ffmpeg_path.clone();
                    self.settings_ui.snap_distance_px = self.settings.snap_distance_px;
                    ui.close();
                }
            });
            ui.menu_button("编辑", |ui| {
                if ui.button("去重叠").clicked() {
                    self.remove_overlaps();
                    ui.close();
                }
            });
        });
    }

    /// 执行「编辑 → 去重叠」：从第二行起逐行裁掉与前面各行基准重叠的时间区域。
    fn remove_overlaps(&mut self) {
        let min_len = min_interval_len(self.player.duration());
        let report = self.annotation.dedup_overlaps(min_len);
        // 区间下标与数量可能变化，原选中项已失效。
        self.timeline.clear_selection();
        if report.is_noop() {
            self.status = "去重叠完成：未发现重叠区间".to_string();
            log::info!("去重叠完成：未发现重叠区间");
            return;
        }
        self.dirty = true;
        self.status = format!(
            "去重叠完成：删除 {} 个、切分 {} 个、裁短 {} 个、丢弃过短 {} 个",
            report.removed, report.split, report.trimmed, report.dropped
        );
        log::info!("去重叠完成：{}", self.status);
    }

    /// 绘制视频显示区（黑底、等比缩放居中），并处理拖放打开。
    fn video_panel(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        // 拖入文件：走与「文件 → 打开文件」相同的打开逻辑。
        self.handle_dropped_files(&ctx);
        let dragging = !ctx.input(|i| i.raw.hovered_files.is_empty());

        let height = (ui.available_height() - CONTROL_BAR_H).max(80.0);
        let (response, painter) =
            ui.allocate_painter(Vec2::new(ui.available_width(), height), Sense::hover());
        let rect = response.rect;
        painter.rect_filled(rect, 0.0, Color32::BLACK);

        match self.texture.as_ref() {
            Some(texture) => {
                let size = texture.size_vec2();
                if size.x > 0.0 && size.y > 0.0 {
                    let scale = (rect.width() / size.x).min(rect.height() / size.y);
                    let draw = Vec2::new(size.x * scale, size.y * scale);
                    let image_rect = Rect::from_center_size(rect.center(), draw);
                    painter.image(
                        texture.id(),
                        image_rect,
                        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
            }
            None => {
                painter.text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    "请通过 文件 → 打开文件 选择视频",
                    FontId::proportional(16.0),
                    Color32::GRAY,
                );
            }
        }

        if let Some(video) = self.video_path.as_deref() {
            let meta = self.player.meta();
            let source = match meta {
                Some(meta) => format!("{}x{}", meta.width, meta.height),
                None => "未知分辨率".to_string(),
            };
            let (dw, dh) = self.player.frame_size();
            let mark = if self.dirty { " *" } else { "" };
            painter.text(
                rect.left_top() + Vec2::new(8.0, 6.0),
                Align2::LEFT_TOP,
                format!(
                    "{}{mark}  {source}（解码 {dw}x{dh}）",
                    file_name_of(Some(video))
                ),
                FontId::proportional(13.0),
                Color32::WHITE,
            );
        }

        // 拖拽悬停时给出提示，让用户知道松手即可打开。
        if dragging {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "松开以打开该视频",
                FontId::proportional(18.0),
                Color32::from_rgb(255, 200, 80),
            );
        }
    }

    /// 处理拖放到窗口的文件：只接受视频文件，其余给出提示。
    fn handle_dropped_files(&mut self, ctx: &Context) {
        let dropped: Vec<PathBuf> = ctx
            .input(|i| i.raw.dropped_files.clone())
            .iter()
            .map(|file| file.path().to_path_buf())
            .collect();
        if dropped.is_empty() {
            return;
        }
        let mut notice: Option<String> = None;
        for path in dropped {
            // 只拿到文件名（无目录）时无法定位本地文件。
            if !path.is_absolute() {
                notice = Some("无法获取文件路径，请使用 文件 → 打开文件".to_string());
                log::warn!("拖放文件只有文件名（{}），无法获取完整路径", path.display());
                continue;
            }
            if !is_video_file(&path) {
                notice = Some("只支持拖入视频文件".to_string());
                log::warn!("忽略非视频拖放文件：{}", path.display());
                continue;
            }
            log::info!("拖放打开视频：{}", path.display());
            self.open_video(ctx, path);
        }
        if let Some(msg) = notice {
            if self.error.is_none() {
                self.error = Some(msg);
            }
        }
    }

    /// 把吸附开关与半径同步给时间轴（每帧调用）。
    fn sync_snap(&mut self) {
        self.timeline
            .set_snap(self.snap_enabled, self.settings.snap_distance_px as f32);
    }

    /// 绘制控制条：播放/暂停、倍速、节点、拆分、吸附、时间显示。
    fn control_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let playing = self.player.is_playing();
            // 随包字体不含媒体控制符号，这里只用纯中文，避免出现豆腐块。
            let label = if playing { "暂停" } else { "播放" };
            // 未载入视频时按钮置灰，避免误以为已在播放。
            if ui
                .add_enabled(
                    self.video_path.is_some(),
                    egui::Button::new(label).min_size(Vec2::new(PLAY_BTN_W, CONTROL_BTN_H)),
                )
                .clicked()
            {
                self.player.toggle_play();
            }
            let speed = self.player.speed();
            let speed_label = format!("{speed:.0}x");
            if ui
                .add_sized(
                    [CONTROL_BTN_W, CONTROL_BTN_H],
                    egui::Button::new(speed_label),
                )
                .clicked()
            {
                let next = next_speed(speed);
                self.player.set_speed(next);
                self.status = format!("倍速 {next:.0}x");
                log::info!("倍速由 {:.0}x 切换为 {:.0}x", speed, next);
            }
            if ui
                .add_sized([CONTROL_BTN_W, CONTROL_BTN_H], egui::Button::new("节点"))
                .clicked()
            {
                self.add_node_mark();
            }
            if ui
                .add_sized([CONTROL_BTN_W, CONTROL_BTN_H], egui::Button::new("拆分"))
                .clicked()
            {
                self.split_selected_interval();
            }
            // 吸附开关：开启后绘制时间区域时自动对齐到播放指针与节点记号。
            let resp = ui
                .add_sized(
                    [CONTROL_BTN_W, CONTROL_BTN_H],
                    egui::Button::selectable(self.snap_enabled, "吸附"),
                )
                .on_hover_text("开启后：绘制时间区域时，靠近播放指针或节点记号会自动吸附");
            if resp.clicked() {
                self.snap_enabled = !self.snap_enabled;
                self.status = if self.snap_enabled {
                    format!("吸附已开启（半径 {}px）", self.settings.snap_distance_px)
                } else {
                    "吸附已关闭".to_string()
                };
                log::info!(
                    "吸附开关切换为 {}（半径 {}px）",
                    if self.snap_enabled { "开" } else { "关" },
                    self.settings.snap_distance_px
                );
            }
            if !self.status.is_empty() {
                ui.label(egui::RichText::new(&self.status).small().weak());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(format!(
                    "{} / {}",
                    format_hms(self.player.position()),
                    format_hms(self.player.duration())
                ));
            });
        });
    }

    /// 绘制文件浏览窗口。
    fn file_browser_window(&mut self, ctx: &Context) {
        if !self.browser.open {
            return;
        }
        egui::Window::new("打开文件")
            .collapsible(false)
            .resizable(true)
            .default_width(560.0)
            .min_width(400.0)
            .max_width(1000.0)
            .show(ctx, |ui| self.file_browser_content(ui));
    }

    /// 文件浏览窗口的内容（与窗口外壳分离，便于单独测试尺寸）。
    fn file_browser_content(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if ui.button("上级目录").clicked() {
                if let Some(parent) = self.browser.dir.parent().map(|p| p.to_path_buf()) {
                    self.browser.navigate(&parent);
                }
            }
            ui.add(
                // 固定宽度：无限宽度会把窗口撑到屏幕宽，导致无法缩小。
                egui::TextEdit::singleline(&mut self.browser.path_input)
                    .desired_width(PATH_INPUT_W)
                    .hint_text("目录或视频文件路径"),
            );
            if ui.button("转到").clicked() {
                self.browser.goto_input();
            }
        });
        if let Some(error) = self.browser.error.clone() {
            ui.colored_label(Color32::from_rgb(220, 80, 80), error);
        }
        ui.separator();

        let items: Vec<(PathBuf, String, bool)> = self
            .browser
            .entries
            .iter()
            .map(|item| (item.path.clone(), item.name.clone(), item.is_dir))
            .collect();
        egui::ScrollArea::vertical()
            .max_height(340.0)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (path, name, is_dir) in items {
                    self.browser_entry(ui, &path, &name, is_dir);
                }
            });

        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("打开").clicked() {
                if let Some(path) = self.browser.selected.clone() {
                    let ctx = ui.ctx().clone();
                    self.open_video(&ctx, path);
                    self.browser.open = false;
                } else {
                    self.browser.error = Some("请先选择一个视频文件".to_string());
                }
            }
            if ui.button("取消").clicked() {
                self.browser.open = false;
            }
        });
    }

    /// 绘制一条文件/目录条目；选中项加亮显示。
    fn browser_entry(&mut self, ui: &mut Ui, path: &Path, name: &str, is_dir: bool) {
        // 随包字体不含 emoji 图标，改用纯文本前缀。
        let icon = if is_dir { "[目录] " } else { "[视频] " };
        let text = format!("{icon} {name}");
        let selected = self.browser.selected.as_deref() == Some(path);
        let row_h = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
        let width = ui.available_width();
        let (rect, response) = ui.allocate_exact_size(Vec2::new(width, row_h), Sense::click());

        // 选中加亮 / 悬停提示：Label 的 selectable 只支持文本选择，不绘制高亮。
        let vis = ui.visuals();
        if selected {
            ui.painter().rect_filled(rect, 3.0, vis.selection.bg_fill);
            ui.painter().rect_stroke(
                rect,
                3.0,
                Stroke::new(1.0, vis.selection.stroke.color),
                StrokeKind::Inside,
            );
        } else if response.hovered() {
            ui.painter()
                .rect_filled(rect, 3.0, vis.widgets.hovered.bg_fill);
        }
        let text_color = if selected {
            vis.selection.stroke.color
        } else {
            vis.text_color()
        };
        ui.painter().text(
            rect.left_top() + Vec2::new(4.0, 2.0),
            Align2::LEFT_TOP,
            &text,
            FontId::proportional(14.0),
            text_color,
        );

        if response.clicked() {
            if is_dir {
                self.browser.navigate(path);
            } else {
                self.browser.selected = Some(path.to_path_buf());
                log::info!("文件浏览器选中：{}", path.display());
            }
        }
        if response.double_clicked() && !is_dir {
            let ctx = ui.ctx().clone();
            self.open_video(&ctx, path.to_path_buf());
            self.browser.open = false;
        }
    }

    /// 绘制设置窗口。
    fn settings_window(&mut self, ctx: &Context) {
        if !self.settings_ui.open {
            return;
        }
        egui::Window::new("设置")
            .collapsible(false)
            .resizable(false)
            .default_width(420.0)
            .show(ctx, |ui| {
                egui::ComboBox::from_label("显示分辨率")
                    .selected_text(self.settings_ui.preset.label())
                    .show_ui(ui, |ui| {
                        for preset in DisplayPreset::ALL {
                            ui.selectable_value(
                                &mut self.settings_ui.preset,
                                preset,
                                preset.label(),
                            );
                        }
                    });
                ui.add_space(6.0);
                ui.label("ffmpeg 路径（留空表示自动查找）");
                ui.add(
                    // 固定宽度：无限宽度会把窗口撑到屏幕宽。
                    egui::TextEdit::singleline(&mut self.settings_ui.ffmpeg_path)
                        .desired_width(PATH_INPUT_W + 60.0)
                        .hint_text("例如 C:\\ffmpeg\\bin\\ffmpeg.exe"),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label("吸附距离");
                    let mut distance = self.settings_ui.snap_distance_px as f32;
                    let resp = ui.add(
                        egui::DragValue::new(&mut distance)
                            .range(
                                SNAP_DISTANCE_PX_RANGE.0 as f32..=SNAP_DISTANCE_PX_RANGE.1 as f32,
                            )
                            .suffix(" px"),
                    );
                    if resp.changed() {
                        self.settings_ui.snap_distance_px = distance.round() as u32;
                    }
                });
                ui.label("绘制时间区域时靠近播放指针/节点记号的吸附范围（0 表示不吸附）");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("确定").clicked() {
                        self.apply_settings();
                        self.settings_ui.open = false;
                    }
                    if ui.button("取消").clicked() {
                        self.settings_ui.open = false;
                    }
                    if ui.button("恢复默认").clicked() {
                        self.settings_ui.preset = DisplayPreset::default_preset();
                        self.settings_ui.ffmpeg_path.clear();
                        self.settings_ui.snap_distance_px = SNAP_DISTANCE_PX_DEFAULT;
                    }
                });
            });
    }

    /// 绘制覆盖确认对话框。
    fn overwrite_dialog(&mut self, ctx: &Context) {
        let Some(target) = self.overwrite_target.clone() else {
            return;
        };
        egui::Window::new("确认覆盖")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(format!("文件已存在，是否覆盖？\n{}", target.display()));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("覆盖").clicked() {
                        self.overwrite_target = None;
                        self.write_annotation(&target);
                    }
                    if ui.button("取消").clicked() {
                        self.overwrite_target = None;
                    }
                });
            });
    }
}

impl eframe::App for VideoAnnotatorApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let Some(path) = self.auto_open.take() {
            log::info!("自动打开视频：{}", path.display());
            self.exit_after_first_frame = true;
            self.open_video(&ctx, path);
        }
        self.handle_shortcuts(&ctx);
        self.tick_player(&ctx);

        egui::Panel::top("menu_bar").show(ui, |ui| self.menu_bar(ui));

        let duration = self.player.duration();
        let position = self.player.position();
        egui::Panel::bottom("timeline_panel")
            // 固定高度：可拖动的上边缘会把整个标注区域往上挪（视频区出现黑块）。
            .resizable(false)
            .show(ui, |ui| {
                // 未载入视频时禁用时间轴交互，避免无意义的 seek 与建车道。
                let interactive = self.video_path.is_some();
                // 把吸附开关与半径推给时间轴：吸附只在绘制时间区域时生效。
                self.sync_snap();
                let response =
                    self.timeline
                        .show(ui, &mut self.annotation, duration, position, interactive);
                self.handle_timeline_response(response);
            });

        egui::CentralPanel::default().show(ui, |ui| {
            if let Some(error) = self.error.clone() {
                ui.colored_label(Color32::from_rgb(230, 90, 90), error);
            }
            self.video_panel(ui);
            self.control_bar(ui);
        });

        self.file_browser_window(&ctx);
        self.settings_window(&ctx);
        self.overwrite_dialog(&ctx);

        // 时间轴在本帧之后才可能触发 seek：此时还没有等到新画面，
        // 必须主动要一次重绘，否则界面会停在旧画面不再刷新。
        if self.frame_pending {
            ctx.request_repaint();
        }
    }
}

/// 自绘文件浏览面板的状态。
struct FileBrowser {
    /// 是否显示面板。
    open: bool,
    /// 当前目录。
    dir: PathBuf,
    /// 手动编辑的路径文本。
    path_input: String,
    /// 当前目录条目。
    entries: Vec<DirEntryItem>,
    /// 选中的视频文件。
    selected: Option<PathBuf>,
    /// 最近一次错误提示。
    error: Option<String>,
}

/// 文件浏览面板中的一个条目。
struct DirEntryItem {
    /// 完整路径。
    path: PathBuf,
    /// 显示名。
    name: String,
    /// 是否为目录。
    is_dir: bool,
}

impl FileBrowser {
    /// 新建浏览面板，初始目录为当前工作目录。
    fn new() -> Self {
        let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let mut browser = Self {
            open: false,
            dir: PathBuf::new(),
            path_input: String::new(),
            entries: Vec::new(),
            selected: None,
            error: None,
        };
        browser.navigate(&dir);
        browser
    }

    /// 重新读取当前目录内容。
    fn reload(&mut self) {
        let dir = self.dir.clone();
        self.navigate(&dir);
    }

    /// 切换到指定目录并读取内容。
    fn navigate(&mut self, dir: &Path) {
        self.dir = dir.to_path_buf();
        self.path_input = dir.to_string_lossy().to_string();
        self.selected = None;
        self.entries.clear();
        self.error = None;

        match fs::read_dir(dir) {
            Ok(iter) => {
                for entry in iter.flatten() {
                    let path = entry.path();
                    let name = entry.file_name().to_string_lossy().to_string();
                    if path.is_dir() {
                        self.entries.push(DirEntryItem {
                            path,
                            name,
                            is_dir: true,
                        });
                    } else if is_video_file(&path) {
                        self.entries.push(DirEntryItem {
                            path,
                            name,
                            is_dir: false,
                        });
                    }
                }
                self.entries.sort_by(|a, b| {
                    b.is_dir
                        .cmp(&a.is_dir)
                        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                });
            }
            Err(e) => {
                self.error = Some(format!("读取目录失败：{e}"));
                log::warn!("读取目录失败 {}: {e}", dir.display());
            }
        }
    }

    /// 处理路径输入框的“转到”动作。
    fn goto_input(&mut self) {
        let input = self.path_input.trim().to_string();
        if input.is_empty() {
            return;
        }
        let path = PathBuf::from(&input);
        if path.is_dir() {
            self.navigate(&path);
        } else if path.is_file() && is_video_file(&path) {
            self.selected = Some(path);
            self.error = None;
        } else {
            self.error = Some(format!("路径不存在或不是视频：{input}"));
        }
    }
}

/// 设置窗口的临时状态。
struct SettingsUi {
    /// 是否显示窗口。
    open: bool,
    /// 待选显示档位。
    preset: DisplayPreset,
    /// 待填 ffmpeg 路径。
    ffmpeg_path: String,
    /// 待填吸附距离（px）。
    snap_distance_px: u32,
}

/// 秒 → `HH:MM:SS`。
pub fn format_hms(seconds: f64) -> String {
    let total = if seconds.is_finite() && seconds > 0.0 {
        seconds as u64
    } else {
        0
    };
    format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        (total % 3600) / 60,
        total % 60
    )
}

/// 判断路径是否为受支持的视频文件。
pub fn is_video_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .map(|e| VIDEO_EXTS.contains(&e.as_str()))
        .unwrap_or(false)
}

/// 标注文件路径：与视频同目录、同名的 `.yaml`。
///
/// 扩展名是**追加到主干名**而不是替换：`2024.01.15.mp4` → `2024.01.15.yaml`。
/// 替换会把 `2024.01.15.mp4` 与 `2024.01.20.mp4` 撞成同一个 `2024.01.yaml`，
/// 导致两个视频互相覆盖标注。
pub fn annotation_path(video: &Path) -> PathBuf {
    annotation_path_with_ext(video, "yaml")
}

/// 旧版标注文件路径：与视频同目录、同名的 `.txt`（仅用于读取兼容）。
///
/// 旧版是"替换扩展名"的结果，所以这里必须沿用同样的规则才能找到历史文件。
pub fn legacy_annotation_path(video: &Path) -> PathBuf {
    let stem = video
        .file_stem()
        .map(|s| s.to_os_string())
        .unwrap_or_else(|| "video".into());
    video.with_file_name(stem).with_extension("txt")
}

/// 用主干名加后缀生成标注路径（保留文件名里原有的点，避免路径碰撞）。
fn annotation_path_with_ext(video: &Path, ext: &str) -> PathBuf {
    let stem = video
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "video".to_string());
    video.with_file_name(format!("{stem}.{ext}"))
}

/// 原子写临时文件路径：与目标同目录的 `<文件名>.tmp`。
fn temp_path_for(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "annotation".to_string());
    target.with_file_name(format!("{name}.tmp"))
}

/// 下一个倍速：1x → 2x → 3x → 1x。
pub fn next_speed(current: f64) -> f64 {
    if current < 1.5 {
        2.0
    } else if current < 2.5 {
        3.0
    } else {
        1.0
    }
}

/// 播放指针是否严格位于区间内部（拆分的前置条件）。
pub fn pointer_inside(interval: Interval, position: f64) -> bool {
    position > interval.start && position < interval.end
}

/// 取文件名（不含路径）。
fn file_name_of(path: Option<&Path>) -> String {
    path.and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "未命名".to_string())
}

/// 加载中文字体并设置给 egui；找不到任何字体时仅告警，不 panic。
pub fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let mut installed = false;
    for path in font_candidates() {
        match fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() => {
                let data = FontData::from_owned(bytes);
                fonts
                    .font_data
                    .insert(CJK_FONT_NAME.to_string(), Arc::new(data));
                for family in [FontFamily::Proportional, FontFamily::Monospace] {
                    if let Some(list) = fonts.families.get_mut(&family) {
                        list.insert(0, CJK_FONT_NAME.to_string());
                    }
                }
                log::info!("已加载中文字体：{}", path.display());
                installed = true;
                break;
            }
            Ok(_) => {
                log::warn!("字体文件为空，已跳过：{}", path.display());
            }
            Err(_) => continue,
        }
    }
    if !installed {
        log::warn!("未找到任何中文字体，界面中文可能显示为方块");
    }
    ctx.set_fonts(fonts);
}

/// 中文字体候选路径：随包字体优先，其次系统字体。
fn font_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("fonts").join("NotoSansSC.ttf"));
            // 开发期布局：<exe_dir>/../../assets/fonts/NotoSansSC.ttf
            let mut up = dir.to_path_buf();
            for _ in 0..3 {
                candidates.push(up.join("assets").join("fonts").join("NotoSansSC.ttf"));
                match up.parent() {
                    Some(parent) => up = parent.to_path_buf(),
                    None => break,
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("assets").join("fonts").join("NotoSansSC.ttf"));
    }
    if cfg!(windows) {
        let fonts = PathBuf::from(r"C:\Windows\Fonts");
        for name in ["simhei.ttf", "Deng.ttf", "msyh.ttc"] {
            candidates.push(fonts.join(name));
        }
    } else {
        candidates.push(PathBuf::from(
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        ));
        candidates.push(PathBuf::from(
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        ));
        candidates.push(PathBuf::from(
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        ));
    }
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用临时目录，析构时自动删除，避免在仓库里留下残留文件。
    struct TempDir(PathBuf);

    impl TempDir {
        /// 新建临时目录（已存在则先清空）。
        fn new(case: &str) -> Self {
            let path = std::env::temp_dir().join(format!("video_annotator_app_{case}"));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("应当能创建临时目录");
            Self(path)
        }

        /// 目录内的文件路径。
        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// 构造一个用于界面测试的应用实例。
    fn test_app() -> VideoAnnotatorApp {
        VideoAnnotatorApp::new(Settings::default(), None)
    }

    /// 构造带一条车道、两个区间的标注文档。
    fn sample_annotation() -> Annotation {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_lane();
        ann.lanes[0].intervals = vec![
            Interval {
                start: 12.345,
                end: 20.1,
            },
            Interval {
                start: 30.0,
                end: 45.5,
            },
        ];
        ann
    }

    /// 在给定屏幕尺寸下绘制文件浏览内容，返回内容最小尺寸、绘制形状与选中色。
    fn run_browser_frame(
        ctx: &egui::Context,
        app: &mut VideoAnnotatorApp,
        screen: egui::Vec2,
    ) -> (egui::Rect, Vec<egui::epaint::Shape>, Color32) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), screen)),
            ..Default::default()
        };
        let mut min_rect = egui::Rect::ZERO;
        let mut selection_fill = Color32::TRANSPARENT;
        let mut out = ctx.run_pass(input, |ctx| {
            ctx.root_ui(|ui| {
                selection_fill = ui.visuals().selection.bg_fill;
                app.file_browser_content(ui);
                min_rect = ui.min_rect();
            });
        });
        let shapes = out.shapes.drain(..).map(|cs| cs.shape).collect();
        out.drop_without_applying_deltas();
        (min_rect, shapes, selection_fill)
    }

    #[test]
    fn file_browser_content_min_width_fits_available_width() {
        let ctx = egui::Context::default();
        let mut app = test_app();
        // 放入一个超长路径，验证输入框不会把窗口撑爆。
        app.browser.path_input =
            "E:\\视频素材\\2026年\\项目A\\某个很长的子目录\\最终版素材\\clip_001.mp4".to_string();
        let screen = egui::vec2(600.0, 800.0);
        let (min_rect, _, _) = run_browser_frame(&ctx, &mut app, screen);
        // 内容最小宽度不能超过可用宽度，否则窗口无法缩小到屏幕以内。
        assert!(
            min_rect.width() <= screen.x + 0.01,
            "内容最小宽度 {} 超过可用宽度 {}",
            min_rect.width(),
            screen.x
        );
    }

    #[test]
    fn selected_file_row_is_highlighted() {
        let ctx = egui::Context::default();
        let mut app = test_app();
        // 造一个视频条目并选中。
        app.browser.entries.push(DirEntryItem {
            path: PathBuf::from("E:\\clip.mp4"),
            name: "clip.mp4".to_string(),
            is_dir: false,
        });
        app.browser.selected = Some(PathBuf::from("E:\\clip.mp4"));

        let (_, shapes, selection_fill) =
            run_browser_frame(&ctx, &mut app, egui::vec2(600.0, 800.0));
        let highlighted = shapes
            .iter()
            .any(|shape| matches!(shape, egui::epaint::Shape::Rect(r) if r.fill == selection_fill));
        assert!(highlighted, "选中的文件没有加亮显示");
    }

    #[test]
    fn format_hms_renders_clock_format() {
        assert_eq!(format_hms(0.0), "00:00:00");
        assert_eq!(format_hms(61.5), "00:01:01");
        assert_eq!(format_hms(3661.0), "01:01:01");
        assert_eq!(format_hms(-5.0), "00:00:00");
        assert_eq!(format_hms(f64::NAN), "00:00:00");
    }

    #[test]
    fn is_video_file_filters_by_extension() {
        assert!(is_video_file(Path::new("a.MP4")));
        assert!(is_video_file(Path::new("dir/b.mkv")));
        assert!(!is_video_file(Path::new("a.txt")));
        assert!(!is_video_file(Path::new("noext")));
    }

    #[test]
    fn annotation_path_replaces_extension() {
        assert_eq!(
            annotation_path(Path::new("D:\\videos\\clip.mp4")),
            PathBuf::from("D:\\videos\\clip.yaml")
        );
        assert_eq!(
            annotation_path(Path::new("/tmp/clip.mkv")),
            PathBuf::from("/tmp/clip.yaml")
        );
    }

    #[test]
    fn annotation_path_keeps_dotted_video_names_distinct() {
        // 旧写法会把它俩撞成同一个 2024.01.yaml，互相覆盖标注。
        let a = annotation_path(Path::new("D:\\videos\\2024.01.15.mp4"));
        let b = annotation_path(Path::new("D:\\videos\\2024.01.20.mp4"));
        assert_ne!(a, b, "带点视频名必须生成不同的标注路径");
        assert_eq!(a, PathBuf::from("D:\\videos\\2024.01.15.yaml"));
        assert_eq!(b, PathBuf::from("D:\\videos\\2024.01.20.yaml"));
    }

    #[test]
    fn legacy_annotation_path_keeps_txt_extension() {
        assert_eq!(
            legacy_annotation_path(Path::new("D:\\videos\\clip.mp4")),
            PathBuf::from("D:\\videos\\clip.txt")
        );
        assert_eq!(
            legacy_annotation_path(Path::new("/tmp/clip.mkv")),
            PathBuf::from("/tmp/clip.txt")
        );
    }

    #[test]
    fn next_speed_cycles_one_two_three() {
        assert_eq!(next_speed(1.0), 2.0);
        assert_eq!(next_speed(2.0), 3.0);
        assert_eq!(next_speed(3.0), 1.0);
        // 非法值按 1x 起算。
        assert_eq!(next_speed(0.0), 2.0);
    }

    #[test]
    fn pointer_inside_requires_strict_interior() {
        let iv = Interval {
            start: 10.0,
            end: 20.0,
        };
        assert!(pointer_inside(iv, 15.0));
        // 端点不算内部。
        assert!(!pointer_inside(iv, 10.0));
        assert!(!pointer_inside(iv, 20.0));
        assert!(!pointer_inside(iv, 25.0));
    }

    #[test]
    fn annotation_is_saved_as_yaml_and_read_back() {
        let dir = TempDir::new("yaml_roundtrip");
        let video = dir.join("clip.mp4");
        let mut app = test_app();
        app.video_path = Some(video.clone());
        app.annotation = sample_annotation();

        let target = annotation_path(&video);
        app.write_annotation(&target);

        // 写出的必须是 YAML（不是旧版纯文本），且可被 YAML 解析器读回。
        let text = fs::read_to_string(&target).expect("应当能读回标注文件");
        assert!(text.starts_with("video: clip"), "不是 YAML 格式：{text}");
        assert!(!text.contains('，'), "不应包含旧版全角分隔符：{text}");
        // 原子写不应留下临时文件。
        assert!(!temp_path_for(&target).exists(), "残留了临时文件");

        let parsed = Annotation::from_yaml(&text).expect("应当能按 YAML 解析");
        assert_eq!(parsed.lanes.len(), 2);
        assert_eq!(parsed.lanes[0].intervals.len(), 2);
        assert!((parsed.lanes[0].intervals[0].start - 12.345).abs() < 1e-9);
        assert!((parsed.lanes[0].intervals[1].end - 45.5).abs() < 1e-9);
        // 保存后不再是未保存状态。
        assert!(!app.dirty);
    }

    #[test]
    fn loading_video_reads_existing_yaml_annotation() {
        let dir = TempDir::new("load_yaml");
        let video = dir.join("clip.mp4");
        let ann = sample_annotation();
        fs::write(annotation_path(&video), ann.to_yaml("clip").as_bytes())
            .expect("应当能写入标注文件");

        let mut app = test_app();
        let note = app.load_annotation_for(&video);

        assert_eq!(app.annotation.lanes.len(), 2);
        assert_eq!(app.annotation.lanes[0].intervals.len(), 2);
        assert!((app.annotation.lanes[0].intervals[0].end - 20.1).abs() < 1e-9);
        // 载入的标注不算未保存修改。
        assert!(!app.dirty);
        assert!(note.contains("已载入标注"), "状态提示异常：{note}");
    }

    #[test]
    fn loading_video_reads_legacy_txt_annotation() {
        let dir = TempDir::new("load_legacy");
        let video = dir.join("clip.mp4");
        fs::write(
            legacy_annotation_path(&video),
            "clip，标注1：[[1.000，2.000]]".as_bytes(),
        )
        .expect("应当能写入旧版标注文件");

        let mut app = test_app();
        let note = app.load_annotation_for(&video);

        assert_eq!(app.annotation.lanes.len(), 1);
        assert!((app.annotation.lanes[0].intervals[0].start - 1.0).abs() < 1e-9);
        assert!(!app.dirty);
        assert!(
            note.contains("已载入旧版 .txt 标注"),
            "状态提示异常：{note}"
        );
    }

    #[test]
    fn loading_broken_annotation_keeps_empty_document() {
        let dir = TempDir::new("load_broken");
        let video = dir.join("clip.mp4");
        fs::write(annotation_path(&video), "这不是 YAML".as_bytes()).expect("应当能写入文件");

        let mut app = test_app();
        app.load_annotation_for(&video);

        assert!(app.annotation.lanes.is_empty());
        assert!(app.error.is_some(), "解析失败应当给出错误提示");
        assert!(!app.dirty);
    }

    #[test]
    fn loading_without_annotation_file_yields_empty_document() {
        let dir = TempDir::new("load_none");
        let video = dir.join("clip.mp4");
        let mut app = test_app();
        let note = app.load_annotation_for(&video);

        assert!(app.annotation.lanes.is_empty());
        assert!(note.is_empty());
        assert!(app.error.is_none());
    }

    /// 生成 1 秒测试视频；ffmpeg 不可用或生成失败时返回 false。
    fn make_test_video(ffmpeg: &Path, video: &Path) -> bool {
        let status = std::process::Command::new(ffmpeg)
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=64x64:r=10",
                "-t",
                "1",
                "-c:v",
                "mpeg4",
            ])
            .arg(video)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        matches!(status, Ok(s) if s.success())
    }

    #[test]
    fn open_video_loads_existing_annotation_file() {
        // 端到端：生成测试视频 → 写入 .yaml 标注 → 打开视频 → 标注被载入。
        let Some(ffmpeg) = ffmpeg::resolve_ffmpeg("") else {
            log::warn!("未找到 ffmpeg，跳过打开视频的端到端测试");
            return;
        };
        if ffmpeg::resolve_ffprobe(&ffmpeg).is_none() {
            log::warn!("未找到 ffprobe，跳过打开视频的端到端测试");
            return;
        }
        let dir = TempDir::new("open_video");
        let video = dir.join("clip.mp4");
        assert!(make_test_video(&ffmpeg, &video), "ffmpeg 生成测试视频失败");
        let ann = sample_annotation();
        fs::write(annotation_path(&video), ann.to_yaml("clip").as_bytes())
            .expect("应当能写入标注文件");

        let ctx = egui::Context::default();
        let mut app = test_app();
        app.open_video(&ctx, video.clone());

        assert_eq!(app.video_path.as_deref(), Some(video.as_path()));
        assert_eq!(app.annotation.lanes.len(), 2, "打开视频后未载入已有标注");
        assert_eq!(app.annotation.lanes[0].intervals.len(), 2);
        assert!((app.annotation.lanes[0].intervals[0].start - 12.345).abs() < 1e-9);
        // 载入的标注不算未保存修改。
        assert!(!app.dirty, "载入的标注不应标记为未保存");
        assert!(
            app.status.contains("已载入标注"),
            "状态提示异常：{}",
            app.status
        );
    }

    #[test]
    fn rgb_frame_matches_color_image_contract() {
        let frame = RgbFrame {
            width: 4,
            height: 2,
            pixels: vec![0; 4 * 2 * 3],
        };
        assert_eq!(frame.byte_len(), frame.pixels.len());
        let image =
            ColorImage::from_rgb([frame.width as usize, frame.height as usize], &frame.pixels);
        assert_eq!(image.size, [4, 2]);
    }

    /// 驱动一帧控制条绘制，返回该帧绘制的形状与控制条占用宽度。
    fn run_control_bar_frame(
        ctx: &egui::Context,
        app: &mut VideoAnnotatorApp,
        events: Vec<egui::Event>,
    ) -> (Vec<egui::epaint::Shape>, f32) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(800.0, 600.0),
            )),
            events,
            ..Default::default()
        };
        let mut width = 0.0;
        let mut out = ctx.run_pass(input, |ctx| {
            ctx.root_ui(|ui| {
                app.control_bar(ui);
                width = ui.min_rect().width();
            });
        });
        let shapes = out.shapes.drain(..).map(|cs| cs.shape).collect();
        out.drop_without_applying_deltas();
        (shapes, width)
    }

    /// 找到控制条里"吸附"按钮的文字位置（点它即可切换吸附开关）。
    fn snap_label_pos(shapes: &[egui::epaint::Shape]) -> egui::Pos2 {
        shapes
            .iter()
            .find_map(|shape| match shape {
                egui::epaint::Shape::Text(t) if t.galley.text() == "吸附" => {
                    Some(t.pos + t.galley.size() / 2.0)
                }
                _ => None,
            })
            .expect("控制条里没有找到\"吸附\"按钮")
    }

    /// 在指定位置点击一次（按下 + 释放两帧）。
    fn click_at(ctx: &egui::Context, app: &mut VideoAnnotatorApp, pos: egui::Pos2) {
        for pressed in [true, false] {
            run_control_bar_frame(
                ctx,
                app,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::default(),
                }],
            );
        }
    }

    #[test]
    fn control_bar_fits_the_minimum_window_width() {
        let ctx = egui::Context::default();
        let mut app = test_app();
        app.status = "吸附已开启（半径 10px）".to_string();
        let (_, width) = run_control_bar_frame(&ctx, &mut app, Vec::new());
        // 窗口最小宽度是 800px：控制条放不下时右侧的时间读数会被裁掉。
        assert!(
            width <= 800.0,
            "控制条宽度 {} 超过窗口最小宽度 800px",
            width
        );
    }

    #[test]
    fn snap_toggle_button_switches_snap_mode() {
        let ctx = egui::Context::default();
        let mut app = test_app();
        assert!(!app.snap_enabled, "吸附默认应为关闭");

        // 第一帧：定位"吸附"按钮。
        let (shapes, _) = run_control_bar_frame(&ctx, &mut app, Vec::new());
        let pos = snap_label_pos(&shapes);

        // 点击：应进入吸附模式。
        click_at(&ctx, &mut app, pos);
        assert!(app.snap_enabled, "点击\"吸附\"按钮后应进入吸附模式");

        // 再点击一次：应退出吸附模式。
        click_at(&ctx, &mut app, pos);
        assert!(!app.snap_enabled, "再次点击\"吸附\"按钮应退出吸附模式");
    }

    #[test]
    fn snap_state_is_pushed_into_timeline() {
        let mut app = test_app();
        app.snap_enabled = true;
        app.settings.snap_distance_px = 18;
        app.sync_snap();
        assert!(app.timeline.is_snap_enabled(), "吸附状态没有传到时间轴");
        assert!(
            (app.timeline.snap_radius() - 18.0).abs() < 0.01,
            "吸附半径没有传到时间轴：{}",
            app.timeline.snap_radius()
        );
    }
}
