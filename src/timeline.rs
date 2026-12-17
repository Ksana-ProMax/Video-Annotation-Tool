//! 时间轴控件：标尺、播放头、标注车道与鼠标交互。

use std::time::Instant;

use egui::{pos2, Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Vec2};

use crate::annotation::Annotation;

/// 车道名列宽（px）。
const NAME_COL_W: f32 = 92.0;
/// 标尺行高（px）。
const RULER_H: f32 = 30.0;
/// 车道行高（px）。
const LANE_H: f32 = 28.0;
/// 新增车道按钮行高（px）。
const BTN_H: f32 = 24.0;
/// 时间轴区域的最大高度（px）；车道超出后改为内部纵向滚动。
const MAX_TIMELINE_H: f32 = 300.0;
/// 纵向滚动条宽度（px）。
const SCROLLBAR_W: f32 = 10.0;
/// 纵向滚动条滑块的最小高度（px）。
const SCROLLBAR_MIN_THUMB: f32 = 24.0;
/// 区间左右边缘的命中容差（px）。
const EDGE_PX: f32 = 4.0;
/// 播放头指针的命中高度（px）。
const PLAYHEAD_H: f32 = 13.0;
/// 播放头指针的命中半宽（px）。
const PLAYHEAD_W: f32 = 8.0;
/// 标尺标签的最小间距（px）。
const MIN_LABEL_PX: f32 = 56.0;
/// 相邻区间块之间的间隙（px）。
const BLOCK_GAP: f32 = 1.5;
/// 空白处按下与松开的最小位移（px），小于该值视为单击，不创建区间。
const CLICK_THRESHOLD_PX: f32 = 3.0;
/// 标尺刻度的候选间隔（秒）。
const RULER_STEPS: [f64; 13] = [
    1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0,
];
/// 拖动播放头时两次 seek 的最小间隔（毫秒），避免每帧重启 ffmpeg。
const SEEK_THROTTLE_MS: u64 = 120;
/// 松开鼠标时判定"位置未变化"的容差（秒）。
const SEEK_EPSILON: f64 = 0.001;

/// 时间轴尺寸指标：可视高度受限，车道超出部分靠内部滚动查看。
#[derive(Debug, Clone, Copy)]
struct Metrics {
    /// 车道区可视高度上限（px）。
    lanes_view_max: f32,
    /// 最大滚动偏移（px）。
    max_scroll: f32,
    /// 时间轴总高度（px）。
    total_h: f32,
}

impl Metrics {
    /// 按车道数量计算尺寸指标。
    fn of(lane_count: usize) -> Self {
        let lanes_content_h = lane_count as f32 * LANE_H;
        let lanes_view_max = (MAX_TIMELINE_H - RULER_H - BTN_H).max(LANE_H);
        let lanes_view_h = lanes_content_h.min(lanes_view_max);
        Self {
            lanes_view_max,
            max_scroll: (lanes_content_h - lanes_view_max).max(0.0),
            total_h: RULER_H + lanes_view_h + BTN_H,
        }
    }
}

/// 时间轴一次绘制与命中测试共用的布局。
#[derive(Debug, Clone, Copy)]
struct Layout {
    /// 整个时间轴区域。
    area: Rect,
    /// 标尺行（整行宽度）。
    ruler: Rect,
    /// 标尺中的轨道部分（与车道区轨道同宽）。
    ruler_track: Rect,
    /// 车道可视区。
    lanes: Rect,
    /// 车道区中的轨道部分（时间轴主体）。
    track: Rect,
    /// 纵向滚动条区域（无滚动时宽度为 0）。
    scrollbar: Rect,
    /// 新增车道按钮行（左下角，车道名列下方）。
    btn: Rect,
    /// 车道区纵向滚动偏移（px）。
    scroll_y: f32,
    /// 最大滚动偏移（px）。
    max_scroll: f32,
}

impl Layout {
    /// 是否属于轨道可交互区域（标尺轨道 + 车道轨道，不含车道名列与滚动条）。
    fn interactive(&self, p: Pos2) -> bool {
        self.ruler_track.contains(p) || self.track.contains(p)
    }
}

/// 时间轴一帧的交互结果。
#[derive(Debug, Clone, Default)]
pub struct TimelineResponse {
    /// 用户拖动播放头请求跳转的时间（秒）。
    pub seek: Option<f64>,
    /// 该跳转发生时是否应先暂停。
    pub pause_after_seek: bool,
    /// 用户点了 "+" 新增车道。
    pub lane_added: bool,
    /// 收到 Delete 键（同时已删除选中区间）。
    pub delete_requested: bool,
    /// 标注内容有变化。
    pub changed: bool,
}

/// 区间被拖动的端点。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Edge {
    /// 起点。
    Start,
    /// 终点。
    End,
}

/// 轨道区的拖拽状态机。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum Drag {
    /// 无拖拽。
    #[default]
    None,
    /// 拖动播放头（标尺区）。
    Seek,
    /// 在车道行空白处按下，准备创建区间。
    Create {
        /// 目标车道下标。
        lane: usize,
        /// 按下时刻（秒），即新区间起点。
        anchor: f64,
        /// 按下时的 x 坐标（px），用于区分单击与拖拽。
        press_x: f32,
    },
    /// 拖动已有区间的某个端点。
    Resize {
        /// 车道下标。
        lane: usize,
        /// 区间下标。
        index: usize,
        /// 被拖动的端点。
        edge: Edge,
        /// 是否已经真正移动过（区分单击与拖拽）。
        moved: bool,
    },
}

/// 轨道区的命中结果。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Hit {
    /// 标尺区（含播放头指针）。
    Seek {
        /// 是否命中播放头指针本体。
        handle: bool,
    },
    /// 区间左右边缘。
    Edge {
        /// 车道下标。
        lane: usize,
        /// 区间下标。
        index: usize,
        /// 命中的端点。
        edge: Edge,
    },
    /// 区间块内部。
    Body {
        /// 车道下标。
        lane: usize,
        /// 区间下标。
        index: usize,
    },
    /// 车道行的空白处。
    Blank {
        /// 车道下标。
        lane: usize,
    },
    /// 未命中任何内容。
    None,
}

/// 时间轴控件的视图状态（选中项、拖拽状态、正在改名的车道）。
#[derive(Debug, Default)]
pub struct Timeline {
    /// 选中的区间（车道下标, 区间下标）。
    selection: Option<(usize, usize)>,
    /// 正在改名的车道下标。
    renaming: Option<usize>,
    /// 改名输入框的内容。
    rename_buf: String,
    /// 本次改名是否已经申请过焦点（避免每帧抢焦点导致无法失焦提交）。
    rename_focus_requested: bool,
    /// 当前拖拽状态。
    drag: Drag,
    /// 拖拽过程中的时间（创建预览的终点 / 播放头位置）。
    preview_end: f64,
    /// 上一次发出 seek 的时刻（拖动节流用）。
    last_seek: Option<Instant>,
    /// 上一次发出 seek 的目标时间（秒）。
    last_seek_time: f64,
    /// 本次拖动已发起的 seek 次数。
    seek_count: u32,
    /// 本次拖动被节流跳过的移动次数。
    skip_count: u32,
    /// 上一次被跳过绘制的标尺标签（避免逐帧重复日志）。
    skipped_label: String,
    /// 车道区纵向滚动偏移（px）。
    scroll_y: f32,
    /// 是否正在拖动纵向滚动条滑块。
    scroll_dragging: bool,
    /// 上一次记录的按钮行位置（用于变化时输出日志）。
    last_btn_row: Option<[f32; 4]>,
}

impl Timeline {
    /// 新建时间轴控件。
    pub fn new() -> Self {
        Self::default()
    }

    /// 绘制时间轴并处理本帧交互，返回交互结果。
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        annotation: &mut Annotation,
        duration: f64,
        position: f64,
    ) -> TimelineResponse {
        let mut resp = TimelineResponse::default();
        let metrics = Metrics::of(annotation.lanes.len());
        let total_w = ui.available_width().max(NAME_COL_W + 160.0);
        // 高度受 MAX_TIMELINE_H 限制，车道过多时不再撑高下方窗口。
        let (area, _) = ui.allocate_exact_size(Vec2::new(total_w, metrics.total_h), Sense::hover());

        // 滚动偏移随内容高度钳制，删除车道后不会越界。
        self.scroll_y = self.scroll_y.clamp(0.0, metrics.max_scroll);
        let layout = self.build_layout(area, &metrics);

        // 滚动处理可能改变偏移，处理后用新偏移重建布局。
        self.handle_scroll(ui, &layout);
        let layout = self.build_layout(area, &metrics);

        // 右列：标尺 + 全部车道轨道（整块自绘并自行命中测试）。
        // 必须先于左列绘制：轨道底纹是不透明填充，晚画会盖住车道名与按钮。
        self.handle_track(ui, &layout, annotation, duration, position, &mut resp);

        // 左列：车道名列（与车道区同步滚动），最后绘制以保证盖在轨道底纹之上。
        self.draw_name_column(ui, annotation, &layout, &mut resp);

        // Delete 键删除选中区间。
        let delete = ui.input(|i| i.key_pressed(egui::Key::Delete));
        if delete && self.renaming.is_none() && self.delete_selected(annotation) {
            resp.delete_requested = true;
            resp.changed = true;
        }
        resp
    }

    /// 由分配到的区域与尺寸指标构造布局。
    fn build_layout(&self, area: Rect, metrics: &Metrics) -> Layout {
        let total_w = area.width();
        let scroll_w = if metrics.max_scroll > 0.0 { SCROLLBAR_W } else { 0.0 };
        let track_w = (total_w - NAME_COL_W - scroll_w).max(1.0);
        // 车道区可视高度同时受分配区域与上限约束。
        let lanes_h = (area.height() - RULER_H - BTN_H).clamp(0.0, metrics.lanes_view_max);
        let ruler = Rect::from_min_size(area.min, Vec2::new(total_w, RULER_H));
        let lanes = Rect::from_min_size(
            area.min + Vec2::new(0.0, RULER_H),
            Vec2::new(total_w, lanes_h),
        );
        Layout {
            area,
            ruler,
            ruler_track: Rect::from_min_size(
                ruler.min + Vec2::new(NAME_COL_W, 0.0),
                Vec2::new(track_w, RULER_H),
            ),
            lanes,
            track: Rect::from_min_size(
                lanes.min + Vec2::new(NAME_COL_W, 0.0),
                Vec2::new(track_w, lanes_h),
            ),
            scrollbar: Rect::from_min_size(
                lanes.min + Vec2::new(total_w - scroll_w, 0.0),
                Vec2::new(scroll_w, lanes_h),
            ),
            // 按钮行固定在左下角：以 area 左边界为起点，不能越过右边界。
            btn: Rect::from_min_max(
                area.min + Vec2::new(0.0, area.height() - BTN_H),
                area.min + Vec2::new(NAME_COL_W, area.height()),
            ),
            scroll_y: self.scroll_y,
            max_scroll: metrics.max_scroll,
        }
    }

    /// 处理滚轮滚动与滚动条拖动。
    fn handle_scroll(&mut self, ui: &egui::Ui, layout: &Layout) {
        if layout.max_scroll <= 0.0 {
            self.scroll_dragging = false;
            return;
        }
        let pointer = ui.input(|i| i.pointer.latest_pos());
        let pressed = ui.input(|i| i.pointer.primary_pressed());
        let down = ui.input(|i| i.pointer.primary_down());
        let released = ui.input(|i| i.pointer.primary_released());

        // 鼠标滚轮：指针位于时间轴内时滚动车道区。
        if pointer.is_some_and(|p| layout.area.contains(p)) {
            let delta = ui.input(|i| i.smooth_scroll_delta.y);
            if delta.abs() > 0.01 {
                self.scroll_y = (self.scroll_y - delta).clamp(0.0, layout.max_scroll);
                log::info!(
                    "时间轴滚动到 {:.1}px（上限 {:.1}px）",
                    self.scroll_y,
                    layout.max_scroll
                );
            }
        }

        let thumb = scrollbar_thumb(layout);
        if pressed {
            if let Some(p) = pointer {
                if thumb.contains(p) {
                    self.scroll_dragging = true;
                } else if layout.scrollbar.contains(p) {
                    // 点击滑块外的空白轨道：按比例定位。
                    let rel = if layout.scrollbar.height() > 0.0 {
                        ((p.y - layout.scrollbar.top()) / layout.scrollbar.height()).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    self.scroll_y = rel * layout.max_scroll;
                    log::info!("点击滚动条，跳转到 {:.1}px", self.scroll_y);
                }
            }
        }
        if self.scroll_dragging && down {
            if let Some(p) = pointer {
                let travel = layout.scrollbar.height() - thumb.height();
                if travel > 0.0 {
                    let rel =
                        ((p.y - layout.scrollbar.top() - thumb.height() * 0.5) / travel).clamp(0.0, 1.0);
                    self.scroll_y = rel * layout.max_scroll;
                }
            }
        }
        if released {
            self.scroll_dragging = false;
        }
    }

    /// 删除当前选中的区间，返回是否真的删除了。
    pub fn delete_selected(&mut self, annotation: &mut Annotation) -> bool {
        let Some((lane, index)) = self.selection else {
            return false;
        };
        if lane >= annotation.lanes.len() || index >= annotation.lanes[lane].intervals.len() {
            self.selection = None;
            return false;
        }
        annotation.remove_interval(lane, index);
        self.selection = None;
        log::info!("删除选中区间 车道#{} 区间#{}", lane, index);
        true
    }

    /// 当前选中的区间（车道下标, 区间下标）。
    pub fn selected(&self) -> Option<(usize, usize)> {
        self.selection
    }

    /// 绘制左列：车道名（双击改名）与新增按钮。
    fn draw_name_column(
        &mut self,
        ui: &mut egui::Ui,
        annotation: &mut Annotation,
        layout: &Layout,
        resp: &mut TimelineResponse,
    ) {
        for i in 0..annotation.lanes.len() {
            let row = lane_row(layout, i);
            // 完全滚出可视区的车道不必创建控件。
            if !row.intersects(layout.lanes) {
                continue;
            }
            let mut cell = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(("lane_name", i))
                    .max_rect(lane_name_cell(layout, i))
                    .layout(name_cell_layout()),
            );
            cell.shrink_clip_rect(layout.lanes);

            if self.renaming == Some(i) {
                // 固定 Id，便于读写 TextEdit 的选区状态。
                let edit_id = cell.make_persistent_id("lane_rename");
                let edit = egui::TextEdit::singleline(&mut self.rename_buf)
                    .desired_width(NAME_COL_W - 6.0)
                    .id(edit_id);
                let r = cell.add(edit);
                if !self.rename_focus_requested {
                    r.request_focus();
                    self.rename_focus_requested = true;
                    // 预选全部文本：第一次输入即为替换，而不是追加到末尾。
                    if select_all_text(&cell, edit_id, &self.rename_buf) {
                        log::info!("改名输入框已预选全部文本：{}", self.rename_buf);
                    } else {
                        log::warn!("改名输入框状态缺失，无法预选文本");
                    }
                }
                let enter = cell.input(|inp| inp.key_pressed(egui::Key::Enter));
                let escape = cell.input(|inp| inp.key_pressed(egui::Key::Escape));
                if escape {
                    self.cancel_rename();
                } else if enter || r.lost_focus() {
                    self.commit_rename(annotation);
                    resp.changed = true;
                }
            } else {
                let name = annotation.lanes[i].name.clone();
                let r = cell.add(egui::Label::new(name).sense(Sense::click()).truncate());
                if r.double_clicked() {
                    self.renaming = Some(i);
                    self.rename_buf = annotation.lanes[i].name.clone();
                    self.rename_focus_requested = false;
                    log::info!("开始重命名车道 #{}", i);
                }
            }
        }

        // 底部 "+" 按钮（固定在可视区底部，不随车道滚动）。
        let btn_row = layout.btn;
        // 位置变化时记一次日志，便于确认按钮没有被裁到可视区之外。
        let btn_key = [
            btn_row.min.x,
            btn_row.min.y,
            btn_row.max.x,
            btn_row.max.y,
        ];
        if self.last_btn_row != Some(btn_key) {
            self.last_btn_row = Some(btn_key);
            log::info!(
                "新增车道按钮位置：x={:.0}..{:.0}，y={:.0}..{:.0}",
                btn_row.min.x,
                btn_row.max.x,
                btn_row.min.y,
                btn_row.max.y
            );
        }
        let mut cell = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("add_lane")
                .max_rect(btn_row)
                .layout(egui::Layout::centered_and_justified(
                    egui::Direction::TopDown,
                )),
        );
        let btn = egui::Button::new("+").min_size(Vec2::new(NAME_COL_W - 12.0, BTN_H - 8.0));
        if cell.add(btn).clicked() {
            annotation.add_lane();
            resp.lane_added = true;
            resp.changed = true;
            // 新增车道后滚动到底部，保证新车道立刻可见。
            let metrics = Metrics::of(annotation.lanes.len());
            self.scroll_y = metrics.max_scroll;
            log::info!("新增车道后滚动到 {:.1}px", self.scroll_y);
        }
    }

    /// 处理轨道区的拖拽状态机并自绘。
    fn handle_track(
        &mut self,
        ui: &egui::Ui,
        layout: &Layout,
        annotation: &mut Annotation,
        duration: f64,
        position: f64,
        resp: &mut TimelineResponse,
    ) {
        let left = layout.track.left();
        let width = layout.track.width();
        let pressed = ui.input(|i| i.pointer.primary_pressed());
        let released = ui.input(|i| i.pointer.primary_released());
        let down = ui.input(|i| i.pointer.primary_down());
        let latest = ui.input(|i| i.pointer.latest_pos());
        let hover = ui.input(|i| i.pointer.hover_pos());

        // 悬停：命中边缘时改为缩放光标。
        if let Some(p) = hover.filter(|p| layout.interactive(*p)) {
            match self.hit_test(annotation, layout, duration, position, p) {
                Hit::Edge { .. } => ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal),
                Hit::Seek { handle: true } => {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal)
                }
                _ => {}
            }
        }

        // 按下：确定拖拽目标。
        if pressed {
            if let Some(p) = latest.filter(|p| layout.interactive(*p)) {
                if self.renaming.is_some() {
                    self.commit_rename(annotation);
                    resp.changed = true;
                }
                match self.hit_test(annotation, layout, duration, position, p) {
                    Hit::Seek { .. } => {
                        self.drag = Drag::Seek;
                        let t = time_at(p.x, duration, left, width);
                        self.preview_end = t;
                        resp.seek = Some(t);
                        resp.pause_after_seek = true;
                        self.last_seek = Some(Instant::now());
                        self.last_seek_time = t;
                        self.seek_count = 1;
                        self.skip_count = 0;
                        log::info!("拖动播放头 seek 到 {:.3}s", t);
                    }
                    Hit::Edge { lane, index, edge } => {
                        self.drag = Drag::Resize {
                            lane,
                            index,
                            edge,
                            moved: false,
                        };
                        log::info!("开始拖动区间端点 车道#{} 区间#{}", lane, index);
                    }
                    Hit::Body { lane, index } => {
                        self.drag = Drag::None;
                        self.selection = Some((lane, index));
                    }
                    Hit::Blank { lane } => {
                        let t = time_at(p.x, duration, left, width);
                        self.drag = Drag::Create {
                            lane,
                            anchor: t,
                            press_x: p.x,
                        };
                        self.preview_end = t;
                    }
                    Hit::None => {
                        self.drag = Drag::None;
                        self.selection = None;
                    }
                }
            }
        }

        // 拖拽过程（按下当帧不处理，避免端点跳变）。
        if down && !pressed {
            match self.drag {
                Drag::Seek => {
                    if let Some(p) = latest {
                        let t = time_at(p.x, duration, left, width);
                        self.preview_end = t;
                        // 节流：拖动过程中最多每 SEEK_THROTTLE_MS 一次 seek。
                        let now = Instant::now();
                        let elapsed = self
                            .last_seek
                            .map(|last| now.duration_since(last).as_millis())
                            .unwrap_or(u128::MAX);
                        if elapsed >= SEEK_THROTTLE_MS as u128 {
                            resp.seek = Some(t);
                            resp.pause_after_seek = true;
                            self.last_seek = Some(now);
                            self.last_seek_time = t;
                            self.seek_count += 1;
                            log::info!("拖动播放头节流后 seek 到 {:.3}s", t);
                        } else {
                            // 只在首次跳过时记日志，避免拖动过程刷屏。
                            if self.skip_count == 0 {
                                log::info!(
                                    "拖动播放头节流：跳过本次 seek（距上次 {}ms < {}ms）",
                                    elapsed,
                                    SEEK_THROTTLE_MS
                                );
                            }
                            self.skip_count += 1;
                        }
                    }
                }
                Drag::Create { .. } => {
                    if let Some(p) = latest {
                        self.preview_end = time_at(p.x, duration, left, width);
                    }
                }
                Drag::Resize {
                    lane, index, edge, ..
                } => {
                    if let Some(p) = latest {
                        let t = time_at(p.x, duration, left, width);
                        apply_resize(annotation, lane, index, edge, t);
                        if let Drag::Resize { moved, .. } = &mut self.drag {
                            *moved = true;
                        }
                    }
                }
                Drag::None => {}
            }
        }

        // 松开：落定。
        if released {
            match self.drag {
                Drag::Create {
                    lane,
                    anchor,
                    press_x,
                } => {
                    let mut end = self.preview_end;
                    let mut release_x = press_x;
                    if let Some(p) = latest {
                        end = time_at(p.x, duration, left, width);
                        release_x = p.x;
                    }
                    let moved = (release_x - press_x).abs();
                    if !is_drag_enough(moved) {
                        log::info!(
                            "空白处单击（位移 {:.1}px < {:.1}px），不创建区间",
                            moved,
                            CLICK_THRESHOLD_PX
                        );
                    } else {
                        let end = if end < anchor { anchor } else { end };
                        if annotation.add_interval(lane, anchor, end).is_some() {
                            resp.changed = true;
                            log::info!("新建区间 车道#{} [{:.3}, {:.3}]", lane, anchor, end);
                        }
                    }
                    self.drag = Drag::None;
                }
                Drag::Resize {
                    lane,
                    index,
                    edge,
                    moved,
                } => {
                    if moved {
                        if let Some(p) = latest {
                            let t = time_at(p.x, duration, left, width);
                            apply_resize(annotation, lane, index, edge, t);
                        }
                        log::info!("区间调整完成 车道#{} 区间#{}", lane, index);
                    }
                    self.drag = Drag::None;
                }
                Drag::Seek => {
                    // 松开鼠标：补发最终位置，保证落点准确。
                    if let Some(p) = latest {
                        let t = time_at(p.x, duration, left, width);
                        self.preview_end = t;
                        if (t - self.last_seek_time).abs() > SEEK_EPSILON {
                            resp.seek = Some(t);
                            resp.pause_after_seek = true;
                            self.seek_count += 1;
                            log::info!("拖动结束，seek 到最终位置 {:.3}s", t);
                        } else {
                            log::info!("拖动结束，位置未变化（{:.3}s），跳过重复 seek", t);
                        }
                    }
                    log::info!(
                        "拖动播放头结束：本次发起 {} 次 seek，节流跳过 {} 次",
                        self.seek_count,
                        self.skip_count
                    );
                    self.last_seek = None;
                    self.drag = Drag::None;
                }
                Drag::None => {}
            }
        }

        self.paint(ui, layout, annotation, duration, position);
    }

    /// 轨道区命中测试：标尺 > 区间边缘 > 区间块 > 空白。
    fn hit_test(
        &self,
        annotation: &Annotation,
        layout: &Layout,
        duration: f64,
        position: f64,
        p: Pos2,
    ) -> Hit {
        let left = layout.track.left();
        let width = layout.track.width();

        // 标尺区：点击即定位播放头。
        if layout.ruler.contains(p) {
            if !layout.ruler_track.contains(p) {
                return Hit::None;
            }
            let hx = time_to_x(position, duration, left, width);
            let handle = (p.x - hx).abs() <= PLAYHEAD_W && p.y < layout.ruler.top() + PLAYHEAD_H;
            return Hit::Seek { handle };
        }

        // 车道区：行号按滚动偏移换算。
        if !layout.lanes.contains(p) {
            return Hit::None;
        }
        // 滚动条与车道名列不参与轨道交互。
        if layout.max_scroll > 0.0 && layout.scrollbar.contains(p) {
            return Hit::None;
        }
        if p.x < layout.track.left() {
            return Hit::None;
        }
        let local_y = p.y - layout.lanes.top() + layout.scroll_y;
        let row = (local_y / LANE_H).floor();
        if row < 0.0 {
            return Hit::None;
        }
        let lane = row as usize;
        if lane >= annotation.lanes.len() {
            return Hit::None;
        }

        // 边缘优先于块体。
        let mut best: Option<(f32, usize, Edge)> = None;
        for (i, iv) in annotation.lanes[lane].intervals.iter().enumerate() {
            let x0 = time_to_x(iv.start, duration, left, width);
            let x1 = time_to_x(iv.end, duration, left, width);
            if x1 - x0 <= 3.0 {
                continue;
            }
            let d0 = (p.x - x0).abs();
            let d1 = (p.x - x1).abs();
            if d0 <= EDGE_PX && best.is_none_or(|b| d0 < b.0) {
                best = Some((d0, i, Edge::Start));
            }
            if d1 <= EDGE_PX && best.is_none_or(|b| d1 < b.0) {
                best = Some((d1, i, Edge::End));
            }
        }
        if let Some((_, index, edge)) = best {
            return Hit::Edge { lane, index, edge };
        }

        for (i, iv) in annotation.lanes[lane].intervals.iter().enumerate() {
            let x0 = time_to_x(iv.start, duration, left, width);
            let x1 = time_to_x(iv.end, duration, left, width);
            if p.x >= x0 && p.x <= x1 {
                return Hit::Body { lane, index: i };
            }
        }
        Hit::Blank { lane }
    }

    /// 自绘轨道区：底纹、标尺、区间块、创建预览、播放头与滚动条。
    fn paint(
        &mut self,
        ui: &egui::Ui,
        layout: &Layout,
        annotation: &Annotation,
        duration: f64,
        position: f64,
    ) {
        let vis = ui.visuals();
        let left = layout.track.left();
        let width = layout.track.width();

        // 标尺底纹与刻度。
        {
            let painter = ui.painter_at(layout.ruler);
            painter.rect_filled(layout.ruler, 0.0, vis.panel_fill);
            let font = FontId::proportional(10.0);
            let step = choose_step(duration, width);
            let bottom = layout.ruler.bottom();
            painter.line_segment(
                [pos2(layout.ruler_track.left(), bottom), pos2(layout.ruler_track.right(), bottom)],
                vis.noninteractive().bg_stroke,
            );
            let ticks = if duration > 0.0 {
                (duration / step).floor() as i64
            } else {
                0
            };
            for i in 0..=ticks {
                let t = i as f64 * step;
                let x = time_to_x(t, duration, left, width);
                if x < left - 1.0 || x > layout.ruler_track.right() + 1.0 {
                    continue;
                }
                painter.line_segment(
                    [pos2(x, bottom - 5.0), pos2(x, bottom)],
                    vis.noninteractive().bg_stroke,
                );
                let label = format_hms(t);
                // 标签居中绘制，右边缘超出轨道则不画（避免被窗口边缘截断）。
                let half = label_width(ui, &label, &font) * 0.5;
                if x + half > layout.ruler_track.right() {
                    if self.skipped_label != label {
                        self.skipped_label = label.clone();
                        log::info!("标尺标签 {} 超出右边界，跳过绘制", label);
                    }
                    continue;
                }
                painter.text(
                    pos2(x, bottom - 6.0),
                    Align2::CENTER_BOTTOM,
                    label,
                    font.clone(),
                    vis.weak_text_color(),
                );
            }
        }

        // 车道区底纹与车道行。
        {
            let painter = ui.painter_at(layout.lanes);
            painter.rect_filled(layout.lanes, 0.0, vis.panel_fill);
            for i in 0..annotation.lanes.len() {
                let row = lane_row(layout, i);
                let c = if i % 2 == 0 {
                    vis.faint_bg_color
                } else {
                    vis.extreme_bg_color
                };
                painter.rect_filled(row, 0.0, c);
            }
        }

        // 区间块。
        {
            let painter = ui.painter_at(layout.lanes);
            for (i, lane) in annotation.lanes.iter().enumerate() {
                let row = lane_row(layout, i);
                for (j, iv) in lane.intervals.iter().enumerate() {
                    let x0 = time_to_x(iv.start, duration, left, width);
                    let x1 = time_to_x(iv.end, duration, left, width);
                    let block = block_rect(x0, x1, row);
                    painter.rect_filled(block, 3.0, lane.color);
                    let stroke = if self.selection == Some((i, j)) {
                        Stroke::new(2.0, Color32::WHITE)
                    } else {
                        Stroke::new(1.0, lane.color.gamma_multiply(0.55))
                    };
                    painter.rect_stroke(block, 3.0, stroke, StrokeKind::Middle);
                }
            }
        }

        // 拖动过程中的实时区间显示。
        {
            let painter = ui.painter_at(layout.lanes);
            if let Drag::Create { lane, anchor, .. } = self.drag {
                let row = lane_row(layout, lane);
                let x0 = time_to_x(anchor, duration, left, width);
                let x1 = time_to_x(self.preview_end, duration, left, width);
                let block = block_rect(x0.min(x1), x0.max(x1), row);
                let color = annotation
                    .lanes
                    .get(lane)
                    .map(|l| l.color)
                    .unwrap_or(Color32::WHITE);
                painter.rect_filled(
                    block,
                    3.0,
                    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 150),
                );
                painter.rect_stroke(
                    block,
                    3.0,
                    Stroke::new(1.5, Color32::WHITE),
                    StrokeKind::Middle,
                );
                // 实时区间读数：起点 → 终点。
                let (s, e) = if self.preview_end < anchor {
                    (self.preview_end, anchor)
                } else {
                    (anchor, self.preview_end)
                };
                painter.text(
                    pos2(block.left() + 4.0, row.top() + 2.0),
                    Align2::LEFT_TOP,
                    format!("{:.3}s → {:.3}s", s, e),
                    FontId::proportional(11.0),
                    Color32::WHITE,
                );
            }
            // 调整端点时的实时读数。
            if let Drag::Resize { lane, index, .. } = self.drag {
                if let Some(iv) = annotation
                    .lanes
                    .get(lane)
                    .and_then(|l| l.intervals.get(index))
                {
                    let row = lane_row(layout, lane);
                    painter.text(
                        pos2(layout.track.left() + 4.0, row.top() + 2.0),
                        Align2::LEFT_TOP,
                        format!("{:.3}s → {:.3}s", iv.start, iv.end),
                        FontId::proportional(11.0),
                        Color32::WHITE,
                    );
                }
            }
        }

        // 播放头指针与竖线。
        {
            let painter = ui.painter();
            let hx = time_to_x(position, duration, left, width)
                .clamp(layout.ruler_track.left(), layout.ruler_track.right());
            let top = layout.ruler.top();
            let _ = painter.add(Shape::convex_polygon(
                vec![
                    pos2(hx - 6.0, top),
                    pos2(hx + 6.0, top),
                    pos2(hx, top + 11.0),
                ],
                Color32::from_rgb(235, 64, 52),
                Stroke::new(1.0, Color32::WHITE),
            ));
            painter.line_segment(
                [pos2(hx, top + 11.0), pos2(hx, layout.lanes.bottom())],
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(235, 64, 52, 110)),
            );
        }

        // 纵向滚动条（仅在车道超出可视高度时出现）。
        if layout.max_scroll > 0.0 {
            let painter = ui.painter_at(layout.scrollbar);
            painter.rect_filled(layout.scrollbar, 2.0, vis.extreme_bg_color);
            let thumb = scrollbar_thumb(layout);
            let fill = if self.scroll_dragging {
                vis.widgets.active.bg_fill
            } else {
                vis.widgets.inactive.bg_fill
            };
            painter.rect_filled(thumb, 3.0, fill);
            painter.rect_stroke(
                thumb,
                3.0,
                vis.noninteractive().bg_stroke,
                StrokeKind::Inside,
            );
        }
    }

    /// 提交改名。
    fn commit_rename(&mut self, annotation: &mut Annotation) {
        if let Some(lane) = self.renaming.take() {
            let name = std::mem::take(&mut self.rename_buf);
            annotation.rename_lane(lane, &name);
            log::info!("车道 #{} 改名提交", lane);
        }
        self.rename_focus_requested = false;
    }

    /// 取消改名。
    fn cancel_rename(&mut self) {
        self.renaming = None;
        self.rename_buf.clear();
        self.rename_focus_requested = false;
        log::info!("取消车道改名");
    }
}

/// 时间 → x 坐标；`duration <= 0` 时按 1 秒处理。
pub fn time_to_x(t: f64, duration: f64, left: f32, width: f32) -> f32 {
    let d = if duration > 0.0 { duration } else { 1.0 };
    left + (t / d) as f32 * width
}

/// x 坐标 → 时间；与 [`time_to_x`] 互为逆运算。
pub fn x_to_time(x: f32, duration: f64, left: f32, width: f32) -> f64 {
    let d = if duration > 0.0 { duration } else { 1.0 };
    if width <= 0.0 {
        return 0.0;
    }
    ((x - left) / width) as f64 * d
}

/// 车道行的矩形（按纵向滚动偏移定位）。
fn lane_row(layout: &Layout, lane: usize) -> Rect {
    Rect::from_min_size(
        layout.lanes.min + Vec2::new(0.0, lane as f32 * LANE_H - layout.scroll_y),
        Vec2::new(layout.lanes.width(), LANE_H),
    )
}

/// 车道名单元的矩形：只占左列宽度，避免名字跑到轨道区。
fn lane_name_cell(layout: &Layout, lane: usize) -> Rect {
    Rect::from_min_size(
        layout.lanes.min + Vec2::new(0.0, lane as f32 * LANE_H - layout.scroll_y),
        Vec2::new(NAME_COL_W, LANE_H),
    )
}

/// 车道名单元的布局：垂直居中、水平靠左（默认的居中布局会把名字画到时间轴中间）。
fn name_cell_layout() -> egui::Layout {
    egui::Layout {
        main_dir: egui::Direction::TopDown,
        main_wrap: false,
        main_align: egui::Align::Center,
        main_justify: false,
        cross_align: egui::Align::Min,
        cross_justify: false,
    }
}

/// 纵向滚动条滑块矩形（内容超出可视高度时才有意义）。
fn scrollbar_thumb(layout: &Layout) -> Rect {
    if layout.max_scroll <= 0.0 || layout.scrollbar.height() <= 0.0 {
        return Rect::ZERO;
    }
    let ratio = (layout.scrollbar.height() / (layout.scrollbar.height() + layout.max_scroll))
        .clamp(0.05, 1.0);
    let h = (layout.scrollbar.height() * ratio)
        .max(SCROLLBAR_MIN_THUMB)
        .min(layout.scrollbar.height());
    let travel = layout.scrollbar.height() - h;
    let y = layout.scrollbar.top() + travel * (layout.scroll_y / layout.max_scroll);
    Rect::from_min_size(
        pos2(layout.scrollbar.left(), y),
        Vec2::new(layout.scrollbar.width(), h),
    )
}

/// 区间块矩形：两端各留一点间隙。
fn block_rect(x0: f32, x1: f32, row: Rect) -> Rect {
    let a = x0 + BLOCK_GAP;
    let b = (x1 - BLOCK_GAP).max(a + 1.0);
    Rect::from_min_max(pos2(a, row.top() + 4.0), pos2(b, row.bottom() - 4.0))
}

/// 指针位置对应的时刻，钳制到有效区间。
fn time_at(x: f32, duration: f64, left: f32, width: f32) -> f64 {
    let t = x_to_time(x, duration, left, width);
    if duration > 0.0 {
        t.clamp(0.0, duration)
    } else {
        t.max(0.0)
    }
}

/// 拖动端点：只改被拖动的一端，且不越过另一端。
fn apply_resize(annotation: &mut Annotation, lane: usize, index: usize, edge: Edge, t: f64) {
    let Some(iv) = annotation
        .lanes
        .get(lane)
        .and_then(|l| l.intervals.get(index))
    else {
        return;
    };
    let (mut start, mut end) = (iv.start, iv.end);
    match edge {
        Edge::Start => start = t.min(end),
        Edge::End => end = t.max(start),
    }
    annotation.resize_interval(lane, index, start, end);
}

/// 位移是否足以判定为拖拽（而非单击）。
fn is_drag_enough(dx: f32) -> bool {
    dx.abs() >= CLICK_THRESHOLD_PX
}

/// 按可用宽度选择不重叠的标尺刻度间隔。
fn choose_step(duration: f64, width: f32) -> f64 {
    let d = if duration > 0.0 { duration } else { 1.0 };
    let w = width.max(1.0) as f64;
    for &s in RULER_STEPS.iter() {
        if s / d * w >= MIN_LABEL_PX as f64 {
            return s;
        }
    }
    RULER_STEPS[RULER_STEPS.len() - 1]
}

/// 秒 → `HH:MM:SS`。
fn format_hms(t: f64) -> String {
    let total = t.max(0.0).floor() as u64;
    format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        (total / 60) % 60,
        total % 60
    )
}

/// 测量文本像素宽度（用于判断标尺标签是否越界）。
fn label_width(ui: &egui::Ui, text: &str, font: &FontId) -> f32 {
    let galley = ui.fonts_mut(|f| {
        f.layout_job(egui::text::LayoutJob::simple(
            text.to_string(),
            font.clone(),
            Color32::WHITE,
            f32::INFINITY,
        ))
    });
    galley.size().x
}

/// 让 TextEdit 预选全部文本，返回是否设置成功。
fn select_all_text(ui: &egui::Ui, id: egui::Id, text: &str) -> bool {
    let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), id) else {
        return false;
    };
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::select_all_str(text)));
    egui::TextEdit::store_state(ui.ctx(), id, state);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_x_round_trip() {
        let (left, width, duration) = (0.0f32, 800.0f32, 120.0f64);
        for t in [0.0, 0.5, 1.0, 13.25, 60.0, 119.9, 120.0] {
            let x = time_to_x(t, duration, left, width);
            let back = x_to_time(x, duration, left, width);
            assert!((back - t).abs() < 0.01, "t={} back={}", t, back);
        }
    }

    #[test]
    fn time_x_round_trip_with_offset() {
        let (left, width, duration) = (92.0f32, 640.0f32, 3600.0f64);
        for t in [0.0, 1.0, 599.0, 1800.0, 3600.0] {
            let x = time_to_x(t, duration, left, width);
            let back = x_to_time(x, duration, left, width);
            assert!((back - t).abs() < 0.01, "t={} back={}", t, back);
        }
    }

    #[test]
    fn zero_duration_is_finite() {
        let x = time_to_x(5.0, 0.0, 0.0, 100.0);
        assert!(x.is_finite());
        let t = x_to_time(50.0, 0.0, 0.0, 100.0);
        assert!(t.is_finite());
    }

    #[test]
    fn negative_duration_is_finite() {
        let x = time_to_x(-3.0, -10.0, 10.0, 100.0);
        assert!(x.is_finite());
        let t = x_to_time(60.0, -10.0, 10.0, 100.0);
        assert!(t.is_finite());
    }

    #[test]
    fn zero_width_is_finite() {
        let t = x_to_time(10.0, 10.0, 0.0, 0.0);
        assert!(t.is_finite());
        let x = time_to_x(1.0, 10.0, 0.0, 0.0);
        assert!(x.is_finite());
    }

    #[test]
    fn choose_step_keeps_labels_apart() {
        for &(duration, width) in &[(60.0, 100.0), (600.0, 800.0), (3600.0, 1000.0)] {
            let step = choose_step(duration, width);
            assert!(step > 0.0);
            assert!(step / duration * width as f64 >= MIN_LABEL_PX as f64 - 0.001);
        }
    }

    #[test]
    fn format_hms_formats_clock() {
        assert_eq!(format_hms(0.0), "00:00:00");
        assert_eq!(format_hms(61.0), "00:01:01");
        assert_eq!(format_hms(3661.0), "01:01:01");
        assert_eq!(format_hms(-1.0), "00:00:00");
    }

    #[test]
    fn click_threshold_rejects_tiny_drag() {
        assert!(!is_drag_enough(0.0));
        assert!(!is_drag_enough(2.9));
        assert!(is_drag_enough(3.0));
        assert!(is_drag_enough(-5.0));
    }

    #[test]
    fn rename_edit_preselects_all_text_so_typing_replaces() {
        let ctx = egui::Context::default();
        let mut buf = "标注1".to_string();
        let id = egui::Id::unique("timeline_rename_test");

        // 第 1 帧：添加输入框、申请焦点并预选全部文本。
        ctx.run_pass(egui::RawInput::default(), |ctx| {
            ctx.root_ui(|ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut buf).id(id));
                r.request_focus();
                assert!(select_all_text(ui, id, &buf));
            });
        })
        .drop_without_applying_deltas();

        // 第 2 帧：选区应覆盖整个文本。
        let mut covers_all = false;
        ctx.run_pass(egui::RawInput::default(), |ctx| {
            ctx.root_ui(|ui| {
                let _ = ui.add(egui::TextEdit::singleline(&mut buf).id(id));
                if let Some(state) = egui::TextEdit::load_state(ctx, id) {
                    if let Some(range) = state.cursor.char_range() {
                        covers_all = range.slice_str(&buf) == buf;
                    }
                }
            });
        })
        .drop_without_applying_deltas();
        assert!(covers_all, "改名输入框未预选全部文本");

        // 第 3 帧：输入新名字应替换整段，而不是追加到末尾。
        let input = egui::RawInput {
            events: vec![egui::Event::Text("clipA".to_string())],
            ..Default::default()
        };
        ctx.run_pass(input, |ctx| {
            ctx.root_ui(|ui| {
                let _ = ui.add(egui::TextEdit::singleline(&mut buf).id(id));
            });
        })
        .drop_without_applying_deltas();
        assert_eq!(buf, "clipA");
    }

    /// 测试用视频时长（秒）。
    const TEST_DURATION: f64 = 20.0;
    /// 测试用屏幕宽度（px）。
    const TEST_SCREEN_W: f32 = 800.0;

    /// 驱动一帧时间轴交互，收集 seek 事件。
    fn run_timeline_frame(
        ctx: &egui::Context,
        timeline: &mut Timeline,
        annotation: &mut Annotation,
        seeks: &mut Vec<f64>,
        events: Vec<egui::Event>,
    ) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(TEST_SCREEN_W, 600.0),
            )),
            events,
            ..Default::default()
        };
        let out = ctx.run_pass(input, |ctx| {
            ctx.root_ui(|ui| {
                let resp = timeline.show(ui, annotation, TEST_DURATION, 0.0);
                if let Some(t) = resp.seek {
                    seeks.push(t);
                }
            });
        });
        out.drop_without_applying_deltas();
    }

    #[test]
    fn dragging_playhead_throttles_seeks_and_lands_on_final_position() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        let mut seeks: Vec<f64> = Vec::new();

        let y = 10.0; // 标尺区域内
        let start_x = 150.0;
        let end_x = 400.0;

        // 按下播放头。
        run_timeline_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![egui::Event::PointerButton {
                pos: egui::pos2(start_x, y),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::default(),
            }],
        );

        // 连续移动 10 次（均落在节流窗口内）。
        for i in 1..=10 {
            let x = start_x + (end_x - start_x) * i as f32 / 20.0;
            run_timeline_frame(
                &ctx,
                &mut timeline,
                &mut annotation,
                &mut seeks,
                vec![egui::Event::PointerMoved(egui::pos2(x, y))],
            );
        }

        // 松开鼠标：补发最终位置。
        run_timeline_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![egui::Event::PointerButton {
                pos: egui::pos2(end_x, y),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::default(),
            }],
        );

        // 10 次移动只应产生"按下"与"松开"两次 seek。
        assert_eq!(seeks.len(), 2, "拖动期间的 seek 未被节流: {seeks:?}");
        let expected = x_to_time(end_x, TEST_DURATION, NAME_COL_W, TEST_SCREEN_W - NAME_COL_W);
        let landed = seeks.last().copied().unwrap_or_default();
        assert!(
            (landed - expected).abs() < 0.05,
            "落点不准：实际 {landed:.3}s，期望 {expected:.3}s"
        );
    }

    /// 测量一帧时间轴占用的高度，并返回该帧绘制的形状。
    fn measured_shapes(
        ctx: &egui::Context,
        timeline: &mut Timeline,
        annotation: &mut Annotation,
    ) -> (f32, Vec<egui::epaint::Shape>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(TEST_SCREEN_W, 600.0),
            )),
            ..Default::default()
        };
        let mut height = 0.0;
        let mut out = ctx.run_pass(input, |ctx| {
            ctx.root_ui(|ui| {
                timeline.show(ui, annotation, TEST_DURATION, 0.0);
                height = ui.min_rect().height();
            });
        });
        let shapes = out.shapes.drain(..).map(|cs| cs.shape).collect();
        out.drop_without_applying_deltas();
        (height, shapes)
    }

    #[test]
    fn timeline_height_is_capped_when_lanes_grow() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        for _ in 0..40 {
            annotation.add_lane();
        }
        let (height, _) = measured_shapes(&ctx, &mut timeline, &mut annotation);
        assert!(
            height <= MAX_TIMELINE_H + 0.01,
            "车道过多时下方高度未受限：{height} > {MAX_TIMELINE_H}"
        );
    }

    #[test]
    fn many_lanes_enable_vertical_scroll() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        for _ in 0..40 {
            annotation.add_lane();
        }
        let metrics = Metrics::of(annotation.lanes.len());
        assert!(metrics.max_scroll > 0.0, "车道超出可视高度时应可滚动");
        measured_shapes(&ctx, &mut timeline, &mut annotation);
        // 滚动偏移被限制在合法范围内。
        assert!(timeline.scroll_y <= metrics.max_scroll);
    }

    #[test]
    fn vertical_scrollbar_is_painted_when_content_overflows() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        for _ in 0..40 {
            annotation.add_lane();
        }
        let (_, shapes) = measured_shapes(&ctx, &mut timeline, &mut annotation);
        // 溢出时应画出纵向滚动条：宽度等于 SCROLLBAR_W 的竖条。
        let has_bar = shapes.iter().any(|shape| {
            matches!(shape, egui::epaint::Shape::Rect(r)
                if (r.rect.width() - SCROLLBAR_W).abs() < 0.5 && r.rect.height() > 50.0)
        });
        assert!(has_bar, "车道超出最大高度时没有绘制纵向滚动条");
    }

    #[test]
    fn add_lane_button_stays_in_left_column() {
        let timeline = Timeline::new();
        for lanes in [0usize, 1, 40] {
            let metrics = Metrics::of(lanes);
            let area = Rect::from_min_size(pos2(8.0, 700.0), Vec2::new(1264.0, metrics.total_h));
            let layout = timeline.build_layout(area, &metrics);
            // 按钮行必须在左列内，且整体落在时间轴区域内。
            assert_eq!(layout.btn.left(), area.left(), "按钮行未与左边界对齐");
            assert!(
                layout.btn.right() <= area.left() + NAME_COL_W,
                "按钮行越过左列右边界：{layout:?}"
            );
            assert_eq!(layout.btn.bottom(), area.bottom(), "按钮行未贴住底边");
            assert!(layout.btn.intersects(area), "按钮行在时间轴区域外：{layout:?}");
            // 按钮行不与车道行重叠。
            assert!(
                layout.btn.top() >= layout.lanes.bottom() - 0.01,
                "按钮行压住车道行：{layout:?}"
            );
        }
    }

    #[test]
    fn lane_name_cell_stays_in_left_column() {
        let timeline = Timeline::new();
        let metrics = Metrics::of(3);
        let area = Rect::from_min_size(pos2(8.0, 700.0), Vec2::new(1264.0, metrics.total_h));
        let layout = timeline.build_layout(area, &metrics);
        for lane in 0..3 {
            let cell = lane_name_cell(&layout, lane);
            assert_eq!(cell.left(), layout.lanes.left(), "车道名未与左列对齐");
            assert_eq!(cell.width(), NAME_COL_W, "车道名单元宽度不是左列宽度");
            assert!(
                cell.right() <= layout.track.left(),
                "车道名单元越过轨道左边界：{cell:?}"
            );
        }
    }

    #[test]
    fn lane_name_is_painted_above_track_background() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        // headless 环境没有中文字形，用 ASCII 名称才能产生可见文本网格。
        annotation.lanes[0].name = "LaneA".to_string();
        let (_, shapes) = measured_shapes(&ctx, &mut timeline, &mut annotation);
        // 名称所在的左列区域。
        let name_col = Rect::from_min_size(pos2(0.0, RULER_H), Vec2::new(NAME_COL_W, LANE_H));
        let last_fill = shapes.iter().rposition(|shape| match shape {
            egui::epaint::Shape::Rect(r) => r.rect.intersects(name_col) && r.rect.width() > 200.0,
            _ => false,
        });
        let last_text = shapes.iter().rposition(|shape| match shape {
            egui::epaint::Shape::Text(t) => {
                Rect::from_min_size(t.pos, t.galley.size()).intersects(name_col)
            }
            _ => false,
        });
        assert!(last_text.is_some(), "车道名文本没有绘制");
        assert!(
            last_fill < last_text,
            "车道名被轨道底纹盖住（底纹绘制在文本之后）"
        );
    }

    #[test]
    fn no_scrollbar_when_content_fits() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        let (_, shapes) = measured_shapes(&ctx, &mut timeline, &mut annotation);
        let has_bar = shapes.iter().any(|shape| {
            matches!(shape, egui::epaint::Shape::Rect(r)
                if (r.rect.width() - SCROLLBAR_W).abs() < 0.5 && r.rect.height() > 50.0)
        });
        assert!(!has_bar, "内容未超出时不应绘制滚动条");
    }

    #[test]
    fn dragging_blank_lane_tracks_preview_interval() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        let mut seeks: Vec<f64> = Vec::new();

        // 车道行位于标尺之下。
        let y = RULER_H + LANE_H * 0.5;
        let x0 = 200.0;
        let x1 = 320.0;

        run_timeline_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![egui::Event::PointerButton {
                pos: egui::pos2(x0, y),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::default(),
            }],
        );
        assert!(
            matches!(timeline.drag, Drag::Create { .. }),
            "车道空白处按下应进入创建状态"
        );

        // 拖动时预览终点应实时跟随鼠标。
        run_timeline_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![egui::Event::PointerMoved(egui::pos2(x1, y))],
        );
        let expected = x_to_time(x1, TEST_DURATION, NAME_COL_W, TEST_SCREEN_W - NAME_COL_W);
        assert!(
            (timeline.preview_end - expected).abs() < 0.05,
            "预览终点未跟随：实际 {:.3}s，期望 {expected:.3}s",
            timeline.preview_end
        );
    }

    #[test]
    fn clicking_lane_name_column_does_not_create_interval() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        let mut seeks: Vec<f64> = Vec::new();

        // 车道名列区域内的点击不应被轨道当成"新建区间"。
        run_timeline_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![egui::Event::PointerButton {
                pos: egui::pos2(20.0, RULER_H + LANE_H * 0.5),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::default(),
            }],
        );
        assert!(
            !matches!(timeline.drag, Drag::Create { .. }),
            "点击车道名列不应触发新建区间"
        );
    }

    #[test]
    fn clicking_scrollbar_does_not_create_interval() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        for _ in 0..40 {
            annotation.add_lane();
        }
        let mut seeks: Vec<f64> = Vec::new();

        // 先跑一帧让布局与滚动条生效，再点击滚动条区域。
        run_timeline_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            Vec::new(),
        );
        let bar_x = TEST_SCREEN_W - SCROLLBAR_W * 0.5;
        run_timeline_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![egui::Event::PointerButton {
                pos: egui::pos2(bar_x, RULER_H + 10.0),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::default(),
            }],
        );
        assert!(
            !matches!(timeline.drag, Drag::Create { .. }),
            "点击滚动条不应触发新建区间"
        );
    }
}
