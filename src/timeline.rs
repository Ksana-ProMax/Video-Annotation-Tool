//! 时间轴控件：标尺、播放头、标注车道与鼠标交互。

use egui::{pos2, Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Vec2};

use crate::annotation::{clamp_new_range, fit_min_len, min_interval_len, Annotation};

/// 车道名列宽（px）。
const NAME_COL_W: f32 = 92.0;
/// 车道名左侧拖动柄宽度（px）：按住它可上下拖动整行。
const GRIP_W: f32 = 16.0;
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
/// 松开鼠标时判定"位置未变化"的容差（秒）。
const SEEK_EPSILON: f64 = 0.001;
/// 缩放上限：可见跨度最小为视频总时长的 1/1000。
const MAX_ZOOM: f64 = 1000.0;
/// 每格滚轮的缩放系数。
const ZOOM_STEP: f64 = 1.15;
/// 横向滚动条滑块的最小宽度（px）。
const HSCROLL_THUMB_MIN_W: f32 = 24.0;
/// 选中的区间块向外扩张的像素数（比未选中的大一圈）。
const SELECTED_GROW: f32 = 2.0;
/// 读数文本与区间块之间的距离（px）。
const READOUT_GAP: f32 = 4.0;
/// 节点记号在标尺内的顶部偏移（px，位于播放头之下）。
const NODE_MARK_TOP: f32 = 11.0;
/// 节点记号菱形的高度（px）。
const NODE_MARK_H: f32 = 11.0;
/// 节点记号的命中半径（px）。
const NODE_HIT_PX: f32 = 7.0;
/// 节点记号颜色（橙）。
const NODE_COLOR: Color32 = Color32::from_rgb(255, 145, 0);

/// 一次吸附命中的结果。
#[derive(Debug, Clone, Copy, PartialEq)]
struct SnapHit {
    /// 吸附到的时刻（秒）。
    time: f64,
    /// 鼠标与目标之间的像素距离。
    dist: f32,
}

/// 时间轴横向视口：当前可见的时间窗口 [start, end]（秒）。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Viewport {
    /// 可见窗口起点（秒）。
    pub start: f64,
    /// 可见窗口终点（秒）。
    pub end: f64,
}

impl Viewport {
    /// 覆盖整段时长。
    pub fn full(duration: f64) -> Self {
        let d = if duration.is_finite() && duration > 0.0 {
            duration
        } else {
            0.0
        };
        Self { start: 0.0, end: d }
    }

    /// 可见跨度（秒）。
    pub fn span(&self) -> f64 {
        (self.end - self.start).max(0.0)
    }

    /// 有效跨度：跨度为 0 时按 1 秒处理，避免除零。
    fn eff_span(&self) -> f64 {
        let s = self.span();
        if s > 0.0 {
            s
        } else {
            1.0
        }
    }

    /// 时间 → x 坐标。
    pub fn time_to_x(&self, t: f64, left: f32, width: f32) -> f32 {
        left + ((t - self.start) / self.eff_span()) as f32 * width
    }

    /// x 坐标 → 时间；与 [`Viewport::time_to_x`] 互为逆运算。
    pub fn x_to_time(&self, x: f32, left: f32, width: f32) -> f64 {
        if width <= 0.0 {
            return self.start;
        }
        self.start + ((x - left) / width) as f64 * self.eff_span()
    }

    /// 钳制到 [0, duration] 且 start <= end。
    pub fn clamp_to(&mut self, duration: f64) {
        let d = if duration.is_finite() && duration > 0.0 {
            duration
        } else {
            0.0
        };
        if !self.start.is_finite() {
            self.start = 0.0;
        }
        if !self.end.is_finite() {
            self.end = d;
        }
        self.start = self.start.clamp(0.0, d);
        self.end = self.end.clamp(0.0, d);
        if self.end < self.start {
            self.end = self.start;
        }
    }
}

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
        let lanes_h = lanes_content_h.min(lanes_view_max);
        Self {
            lanes_view_max,
            max_scroll: (lanes_content_h - lanes_view_max).max(0.0),
            total_h: RULER_H + lanes_h + BTN_H,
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
    /// 横向滚动条区域（按钮行内、轨道宽度范围）。
    hscroll: Rect,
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
    /// 用户拖动了车道顺序。
    pub lane_reordered: bool,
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
    /// 拖动车道名左侧的拖动柄：整行上下换位。
    Reorder {
        /// 被拖动车道的当前下标（每移动一次同步更新）。
        lane: usize,
    },
}

/// 轨道区的命中结果。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Hit {
    /// 标尺上的节点记号（优先于播放头定位）。
    Node {
        /// 节点时间（秒）。
        time: f64,
    },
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
#[derive(Debug)]
pub struct Timeline {
    /// 选中的区间（车道下标, 区间下标）。
    selection: Option<(usize, usize)>,
    /// 正在编辑车道的下标（车道名输入框获得焦点时记录）。
    edit_lane: Option<usize>,
    /// 进入编辑时的车道名，Esc 取消改名时用它还原。
    edit_original: String,
    /// 本次失焦是否由 Esc 引起（Esc 的按键只在当帧可见）。
    edit_escape: bool,
    /// 当前拖拽状态。
    drag: Drag,
    /// 拖拽过程中的时间（创建预览的终点 / 播放头位置）。
    preview_end: f64,
    /// 创建预览的钳制后区间（秒），与数据层写入结果一致。
    preview_range: (f64, f64),
    /// 上一次发出 seek 的目标时间（秒）。
    last_seek_time: f64,
    /// 本次拖动已发起的 seek 次数。
    seek_count: u32,
    /// 上一次被跳过绘制的标尺标签（避免逐帧重复日志）。
    skipped_label: String,
    /// 车道区纵向滚动偏移（px）。
    scroll_y: f32,
    /// 是否正在拖动纵向滚动条滑块。
    scroll_dragging: bool,
    /// 是否正在拖动横向滚动条滑块。
    hscroll_dragging: bool,
    /// 上一次记录的按钮行位置（用于变化时输出日志）。
    last_btn_row: Option<[f32; 4]>,
    /// 横向视口：当前可见的时间窗口。
    view: Viewport,
    /// 缩放倍率（>= 1.0，1.0 表示整段时长铺满轨道宽度）。
    zoom: f64,
    /// 节点记号时间（秒，升序）。
    nodes: Vec<f64>,
    /// 上一次的视频时长（用于检测换视频并重置视口）。
    last_duration: Option<f64>,
    /// 上一次的播放指针位置（用于判断播放指针是否真的移动过）。
    last_position: Option<f64>,
    /// 用户是否主动平移过视口（为 true 时播放指针不再抢回视口）。
    manual_pan: bool,
    /// 是否开启吸附：绘制时间区域时靠近播放指针/节点记号即对齐。
    snap_enabled: bool,
    /// 吸附半径（px）。
    snap_distance_px: f32,
}

impl Default for Timeline {
    fn default() -> Self {
        Self::new()
    }
}

impl Timeline {
    /// 新建时间轴控件。
    pub fn new() -> Self {
        Self {
            selection: None,
            edit_lane: None,
            edit_original: String::new(),
            edit_escape: false,
            drag: Drag::None,
            preview_end: 0.0,
            preview_range: (0.0, 0.0),
            last_seek_time: 0.0,
            seek_count: 0,
            skipped_label: String::new(),
            scroll_y: 0.0,
            scroll_dragging: false,
            hscroll_dragging: false,
            last_btn_row: None,
            view: Viewport::default(),
            zoom: 1.0,
            nodes: Vec::new(),
            last_duration: None,
            last_position: None,
            manual_pan: false,
            snap_enabled: false,
            snap_distance_px: 0.0,
        }
    }

    /// 同步吸附模式与吸附半径（px）：由 app 每帧按设置与开关状态推送。
    pub fn set_snap(&mut self, enabled: bool, distance_px: f32) {
        let distance_px = distance_px.max(0.0);
        if self.snap_enabled != enabled
            || (self.snap_distance_px - distance_px).abs() > f32::EPSILON
        {
            log::info!(
                "吸附模式{}（半径 {:.0}px）",
                if enabled { "开启" } else { "关闭" },
                distance_px
            );
        }
        self.snap_enabled = enabled;
        self.snap_distance_px = distance_px;
    }

    /// 是否处于吸附模式。
    pub fn is_snap_enabled(&self) -> bool {
        self.snap_enabled
    }

    /// 吸附半径（px）。
    pub fn snap_radius(&self) -> f32 {
        self.snap_distance_px
    }

    /// 查找离鼠标最近的吸附目标：播放指针与全部节点记号。
    fn snap_hit(&self, x: f32, layout: &Layout, position: f64) -> Option<SnapHit> {
        if !self.snap_enabled || self.snap_distance_px <= 0.0 {
            return None;
        }
        let left = layout.track.left();
        let width = layout.track.width();
        let mut best: Option<SnapHit> = None;
        // 候选：播放指针 + 节点记号；同一距离时优先播放指针。
        for cand in std::iter::once(position).chain(self.nodes.iter().copied()) {
            let cx = self.view.time_to_x(cand, left, width);
            // 只考虑可见范围内的目标：屏幕外的目标吸不到。
            if cx < left - 1.0 || cx > left + width + 1.0 {
                continue;
            }
            let dist = (x - cx).abs();
            if dist > self.snap_distance_px {
                continue;
            }
            if best.is_none_or(|b| dist < b.dist) {
                best = Some(SnapHit { time: cand, dist });
            }
        }
        best
    }

    /// 指针 x 坐标对应的时刻；开启吸附且靠近目标时返回吸附后的时刻。
    fn time_at_snap(
        &self,
        x: f32,
        duration: f64,
        layout: &Layout,
        position: f64,
    ) -> (f64, Option<SnapHit>) {
        let raw = self.time_at(x, duration, layout);
        match self.snap_hit(x, layout, position) {
            Some(hit) => (hit.time, Some(hit)),
            None => (raw, None),
        }
    }

    /// 绘制时间轴并处理本帧交互，返回交互结果。
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        annotation: &mut Annotation,
        duration: f64,
        position: f64,
        interactive: bool,
    ) -> TimelineResponse {
        let mut resp = TimelineResponse::default();
        let metrics = Metrics::of(annotation.lanes.len());
        let total_w = ui.available_width().max(NAME_COL_W + 160.0);
        // 高度受 MAX_TIMELINE_H 限制，车道过多时不再撑高下方窗口。
        let (area, _) = ui.allocate_exact_size(Vec2::new(total_w, metrics.total_h), Sense::hover());

        // 换视频（时长变化）时重置视口与缩放。
        self.sync_duration(duration);

        // 滚动偏移随内容高度钳制，删除车道后不会越界。
        self.scroll_y = self.scroll_y.clamp(0.0, metrics.max_scroll);
        let layout = self.build_layout(area, &metrics);

        // alt+滚轮缩放（优先于纵向滚动），再处理纵向滚动与横向滚动条。
        self.handle_zoom(ui, &layout, duration);
        self.handle_scroll(ui, &layout);
        self.handle_hscroll(ui, &layout, duration);

        // 滚动处理可能改变偏移，处理后用新偏移重建布局。
        let layout = self.build_layout(area, &metrics);

        // 缩放后播放指针移出可见窗口时自动平移视口。
        self.follow_playhead(duration, position);

        // 右列：标尺 + 全部车道轨道（整块自绘并自行命中测试）。
        // 必须先于左列绘制：轨道底纹是不透明填充，晚画会盖住车道名与按钮。
        self.handle_track(
            ui,
            &layout,
            annotation,
            duration,
            position,
            interactive,
            &mut resp,
        );

        // 左列：车道名列（与车道区同步滚动），最后绘制以保证盖在轨道底纹之上。
        self.draw_name_column(ui, annotation, &layout, interactive, &mut resp);

        // Delete 键删除选中区间；输入框获得焦点时 Delete 属于文本编辑，不动区间。
        let delete = ui.input(|i| i.key_pressed(egui::Key::Delete));
        let editing_text = ui.ctx().egui_wants_keyboard_input();
        if delete && !editing_text && self.delete_selected(annotation) {
            resp.delete_requested = true;
            resp.changed = true;
        }
        resp
    }

    /// 视频时长变化（换视频）时重置视口与缩放。
    fn sync_duration(&mut self, duration: f64) {
        if self.last_duration == Some(duration) {
            return;
        }
        let previous = self.last_duration;
        self.last_duration = Some(duration);
        self.view = Viewport::full(duration);
        self.zoom = 1.0;
        log::info!(
            "视频时长由 {:?} 变为 {:.3}s，重置视口为 [{:.3}, {:.3}]（缩放 1.0）",
            previous,
            duration,
            self.view.start,
            self.view.end
        );
    }

    /// 由分配到的区域与尺寸指标构造布局。
    fn build_layout(&self, area: Rect, metrics: &Metrics) -> Layout {
        let total_w = area.width();
        let scroll_w = if metrics.max_scroll > 0.0 {
            SCROLLBAR_W
        } else {
            0.0
        };
        let track_w = (total_w - NAME_COL_W - scroll_w).max(1.0);
        // 车道区可视高度同时受分配区域与上限约束。
        let lanes_h = (area.height() - RULER_H - BTN_H).clamp(0.0, metrics.lanes_view_max);
        let ruler = Rect::from_min_size(area.min, Vec2::new(total_w, RULER_H));
        let lanes = Rect::from_min_size(
            area.min + Vec2::new(0.0, RULER_H),
            Vec2::new(total_w, lanes_h),
        );
        // 按钮行固定在左下角：以 area 左边界为起点，不能越过右边界。
        let btn = Rect::from_min_max(
            area.min + Vec2::new(0.0, area.height() - BTN_H),
            area.min + Vec2::new(NAME_COL_W, area.height()),
        );
        let track_left = area.min.x + NAME_COL_W;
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
            // 横向滚动条：按钮行内、轨道宽度范围，与纵向滚动条（车道区右侧）不重叠。
            hscroll: Rect::from_min_max(
                pos2(track_left, btn.top()),
                pos2(track_left + track_w, btn.bottom()),
            ),
            btn,
            scroll_y: self.scroll_y,
            max_scroll: metrics.max_scroll,
        }
    }

    /// alt+滚轮缩放：指针必须落在时间轴区域内，且以指针位置为锚点。
    fn handle_zoom(&mut self, ui: &egui::Ui, layout: &Layout, duration: f64) {
        if !ui.input(|i| i.modifiers.alt) {
            return;
        }
        let Some(p) = ui.input(|i| i.pointer.latest_pos()) else {
            return;
        };
        // 指针不在标注区域内时，alt+滚轮无效。
        if !layout.area.contains(p) {
            return;
        }
        let delta = ui.input(|i| i.smooth_scroll_delta.y);
        if delta.abs() < 0.01 {
            return;
        }

        let factor = if delta > 0.0 {
            ZOOM_STEP
        } else {
            1.0 / ZOOM_STEP
        };
        let old_zoom = self.zoom;
        let new_zoom = (old_zoom * factor).clamp(1.0, MAX_ZOOM);
        if (new_zoom - old_zoom).abs() < 1e-9 {
            log::info!(
                "时间轴缩放已达下限（zoom=1.0，可见跨度=总时长 {:.3}s），忽略本次滚轮",
                duration
            );
            return;
        }

        let old_view = self.view;
        let left = layout.track.left();
        let width = layout.track.width();
        let old_span = self.view.eff_span();
        // 锚点：缩放前后指针指向的时刻必须保持不变。
        let anchor_t = self.view.x_to_time(p.x, left, width);
        let rel = ((anchor_t - self.view.start) / old_span).clamp(0.0, 1.0);

        self.zoom = new_zoom;
        // 用户主动缩放：暂停"播放指针自动跟随视口"，保留以鼠标为锚点的结果。
        self.manual_pan = true;
        // 可见跨度永远不超过视频总时长（缩放下限 1.0）。
        let new_span = if duration > 0.0 {
            (duration / new_zoom).min(duration)
        } else {
            0.0
        };
        let max_start = (duration - new_span).max(0.0);
        let new_start = (anchor_t - rel * new_span).clamp(0.0, max_start);
        self.view = Viewport {
            start: new_start,
            end: new_start + new_span,
        };
        self.view.clamp_to(duration);
        log::info!(
            "时间轴缩放 {:.3} → {:.3}：可见区间 [{:.3}, {:.3}] → [{:.3}, {:.3}]（锚点 {:.3}s）",
            old_zoom,
            new_zoom,
            old_view.start,
            old_view.end,
            self.view.start,
            self.view.end,
            anchor_t
        );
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
        // alt+滚轮用于缩放，不能同时触发纵向滚动。
        let alt = ui.input(|i| i.modifiers.alt);

        // 鼠标滚轮：指针位于时间轴内时滚动车道区。
        if !alt && pointer.is_some_and(|p| layout.area.contains(p)) {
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
                    let rel = ((p.y - layout.scrollbar.top() - thumb.height() * 0.5) / travel)
                        .clamp(0.0, 1.0);
                    self.scroll_y = rel * layout.max_scroll;
                }
            }
        }
        if released {
            self.scroll_dragging = false;
        }
    }

    /// 处理横向滚动条：拖动滑块平移视口，点击滑块外按比例跳转。
    fn handle_hscroll(&mut self, ui: &egui::Ui, layout: &Layout, duration: f64) {
        let pressed = ui.input(|i| i.pointer.primary_pressed());
        let down = ui.input(|i| i.pointer.primary_down());
        let released = ui.input(|i| i.pointer.primary_released());
        let pointer = ui.input(|i| i.pointer.latest_pos());
        let thumb = hscroll_thumb(layout.hscroll, &self.view, duration);

        if pressed {
            if let Some(p) = pointer.filter(|p| layout.hscroll.contains(*p)) {
                if self.zoom > 1.0 && thumb.contains(p) {
                    self.hscroll_dragging = true;
                    log::info!("开始拖动横向滚动条滑块");
                } else {
                    let start =
                        hscroll_start_at(layout.hscroll, p.x, duration) - self.view.span() * 0.5;
                    self.set_view_start(start, duration);
                    log::info!("点击横向滚动条：视口起点 → {:.3}s", self.view.start);
                }
                // 用户主动平移：暂停"播放指针自动跟随视口"，别把视口抢回去。
                self.manual_pan = true;
            }
        }
        if self.hscroll_dragging && down {
            if let Some(p) = pointer {
                let left = p.x - thumb.width() * 0.5;
                let start = hscroll_start_at(layout.hscroll, left, duration);
                self.set_view_start(start, duration);
                self.manual_pan = true;
            }
        }
        if released {
            self.hscroll_dragging = false;
        }
    }

    /// 设置视口起点（保持可见跨度不变）。
    fn set_view_start(&mut self, start: f64, duration: f64) {
        let span = self.view.span();
        let max_start = (duration - span).max(0.0);
        let start = start.clamp(0.0, max_start);
        self.view = Viewport {
            start,
            end: start + span,
        };
    }

    /// 缩放后播放指针移出可见窗口时，自动平移视口使其居中。
    fn follow_playhead(&mut self, duration: f64, position: f64) {
        // 只有播放指针自己移动过才跟随；用户手动平移视口时不要抢回。
        let moved = self.last_position != Some(position);
        self.last_position = Some(position);
        if self.zoom <= 1.0 || !moved {
            return;
        }
        if position >= self.view.start && position <= self.view.end {
            // 播放指针回到可视窗口内：解除手动平移，之后恢复自动跟随。
            self.manual_pan = false;
            return;
        }
        if self.manual_pan {
            // 用户正在手动查看别的区间，不抢回视口。
            return;
        }
        let old = self.view;
        let span = self.view.span();
        let start = (position - span * 0.5).clamp(0.0, (duration - span).max(0.0));
        self.view = Viewport {
            start,
            end: start + span,
        };
        log::info!(
            "播放指针 {:.3}s 移出可见区间 [{:.3}, {:.3}]，视口平移到 [{:.3}, {:.3}]",
            position,
            old.start,
            old.end,
            self.view.start,
            self.view.end
        );
    }

    /// 指针位置对应的时刻，钳制到可见窗口与视频时长的交集。
    fn time_at(&self, x: f32, duration: f64, layout: &Layout) -> f64 {
        let t = self
            .view
            .x_to_time(x, layout.track.left(), layout.track.width());
        let lo = self.view.start.max(0.0);
        let hi = self.view.end.min(duration.max(0.0));
        if hi < lo {
            return lo;
        }
        t.clamp(lo, hi)
    }

    /// 计算新建区间的钳制后范围（与数据层一致），用于拖动预览。
    fn clamped_range(
        &self,
        annotation: &Annotation,
        lane: usize,
        anchor: f64,
        mouse: f64,
        duration: f64,
    ) -> (f64, f64) {
        let Some(l) = annotation.lanes.get(lane) else {
            return (anchor.min(mouse), anchor.max(mouse));
        };
        let (s, e) = clamp_new_range(&l.intervals, anchor, mouse);
        let min_len = min_interval_len(duration);
        // 与数据层同一套撑长规则，保证预览与最终写入完全一致。
        let (s, e) = fit_min_len(&l.intervals, s, e, min_len);
        if e - s < min_len {
            log::warn!(
                "预览区间 [{:.3}, {:.3}] 长度 {:.3}s 小于最小 {:.3}s：空隙不足，实际不会创建",
                s,
                e,
                e - s,
                min_len
            );
        }
        (s, e)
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

    /// 清除当前选中的区间（换视频/载入标注后由 app 调用）。
    pub fn clear_selection(&mut self) {
        if self.selection.take().is_some() {
            log::info!("清除选中的时间区域");
        }
    }

    /// 在指定时间添加一个节点记号。
    pub fn add_node(&mut self, time: f64) {
        if !time.is_finite() {
            log::warn!("忽略非法节点时间：{}", time);
            return;
        }
        self.nodes.push(time);
        self.nodes
            .sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        log::info!("添加节点记号 {:.3}s（共 {} 个）", time, self.nodes.len());
    }

    /// 节点记号列表（按时间升序）。
    pub fn nodes(&self) -> &[f64] {
        &self.nodes
    }

    /// 清除全部节点记号。
    pub fn clear_nodes(&mut self) {
        let count = self.nodes.len();
        self.nodes.clear();
        log::info!("清除全部节点记号（共 {} 个）", count);
    }

    /// 清除选中（带原因日志）。
    fn clear_selection_with_reason(&mut self, reason: &str) {
        if self.selection.take().is_some() {
            log::info!("在{}取消选中的时间区域", reason);
        }
    }

    /// 绘制左列：车道名（常驻可编辑的 class 标签）与新增按钮。
    fn draw_name_column(
        &mut self,
        ui: &mut egui::Ui,
        annotation: &mut Annotation,
        layout: &Layout,
        interactive: bool,
        resp: &mut TimelineResponse,
    ) {
        let lane_count = annotation.lanes.len();
        for i in 0..lane_count {
            let row = lane_row(layout, i);
            // 完全滚出可视区的车道不必创建控件。
            if !row.intersects(layout.lanes) {
                continue;
            }
            // 拖动柄占左列最左侧的窄条，车道名输入框整体右移让位。
            let grip = lane_grip(layout, i);
            let text_rect = Rect::from_min_max(
                lane_name_cell(layout, i).min + Vec2::new(GRIP_W, 0.0),
                lane_name_cell(layout, i).max,
            );
            let mut cell = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(("lane_name", i))
                    .max_rect(text_rect)
                    .layout(name_cell_layout()),
            );
            cell.shrink_clip_rect(layout.lanes);
            self.paint_grip(ui, grip, self.reorder_lane() == Some(i));

            // 车道名常驻为输入框：点一下就能改 class 标签，
            // 不再依赖"双击"这种没有提示、容差又只有几个像素的隐藏手势。
            let before = annotation.lanes[i].name.clone();
            let edit = {
                let lane = &mut annotation.lanes[i];
                egui::TextEdit::singleline(&mut lane.name)
                    .id(cell.make_persistent_id("lane_name_edit"))
                    .desired_width(NAME_COL_W - GRIP_W - 8.0)
                    .clip_text(true)
            };
            let r = cell.add(edit);

            // 获得焦点时记下原名：Esc 取消改名时用它还原。
            if r.has_focus() && self.edit_lane != Some(i) {
                self.edit_lane = Some(i);
                self.edit_original = before.clone();
            }
            // Esc 让输入框失焦，但按键只在当帧可见，先把意图记下来。
            // 注意：egui 在处理按键时就已经放弃了焦点，这一帧输入框已经没有焦点了。
            if self.edit_lane == Some(i) && cell.input(|inp| inp.key_pressed(egui::Key::Escape)) {
                self.edit_escape = true;
            }
            // 失焦（含回车）即提交：按规则规范化名字。
            if r.lost_focus() {
                self.commit_lane_name(annotation, i);
            }
            if annotation.lanes[i].name != before {
                resp.changed = true;
            }
        }

        // 底部 "+" 按钮（固定在可视区底部，不随车道滚动）。
        let btn_row = layout.btn;
        // 位置变化时记一次日志，便于确认按钮没有被裁到可视区之外。
        let btn_key = [btn_row.min.x, btn_row.min.y, btn_row.max.x, btn_row.max.y];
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
        // 未载入视频时按钮置灰不可点。
        if cell.add_enabled(interactive, btn).clicked() {
            annotation.add_lane();
            resp.lane_added = true;
            resp.changed = true;
            // 新增车道后滚动到底部，保证新车道立刻可见。
            let metrics = Metrics::of(annotation.lanes.len());
            self.scroll_y = metrics.max_scroll;
            log::info!("新增车道后滚动到 {:.1}px", self.scroll_y);
        }
    }

    /// 当前正在拖动的车道下标（没有拖动时为 None）。
    fn reorder_lane(&self) -> Option<usize> {
        match self.drag {
            Drag::Reorder { lane } => Some(lane),
            _ => None,
        }
    }

    /// 绘制车道名左侧的拖动柄：六个小圆点，悬停或拖动时高亮。
    fn paint_grip(&mut self, ui: &egui::Ui, rect: Rect, active: bool) {
        let vis = ui.visuals();
        let hovered = ui
            .input(|i| i.pointer.hover_pos())
            .is_some_and(|p| rect.contains(p));
        let dot = if active {
            vis.selection.bg_fill
        } else if hovered {
            vis.strong_text_color()
        } else {
            vis.weak_text_color()
        };
        let painter = ui.painter_at(rect);
        let center = rect.center();
        for row in 0..3 {
            for col in 0..2 {
                let p = pos2(
                    center.x - 3.0 + col as f32 * 6.0,
                    center.y - 6.0 + row as f32 * 6.0,
                );
                painter.circle_filled(p, 1.3, dot);
            }
        }
    }

    /// 处理轨道区的拖拽状态机并自绘。
    #[allow(clippy::too_many_arguments)]
    fn handle_track(
        &mut self,
        ui: &egui::Ui,
        layout: &Layout,
        annotation: &mut Annotation,
        duration: f64,
        position: f64,
        interactive: bool,
        resp: &mut TimelineResponse,
    ) {
        let pressed = ui.input(|i| i.pointer.primary_pressed());
        let released = ui.input(|i| i.pointer.primary_released());
        let down = ui.input(|i| i.pointer.primary_down());
        let latest = ui.input(|i| i.pointer.latest_pos());
        let hover = ui.input(|i| i.pointer.hover_pos());

        // 未载入视频：忽略全部时间轴交互，但仍照常绘制。
        if !interactive {
            if pressed {
                log::info!("未载入视频，忽略本次时间轴交互");
            }
            self.drag = Drag::None;
            self.paint(ui, layout, annotation, duration, position);
            return;
        }

        // 悬停：命中边缘时改为缩放光标，命中节点时用指示手型。
        if let Some(p) = hover.filter(|p| layout.interactive(*p)) {
            match self.hit_test(annotation, layout, position, p) {
                Hit::Edge { .. } => ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal),
                Hit::Seek { handle: true } => {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal)
                }
                Hit::Node { .. } => ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand),
                _ => {}
            }
        }

        // 悬停拖动柄：提示这一行可以上下拖动。
        if let Some(p) = hover {
            if hit_lane_grip(layout, annotation.lanes.len(), p).is_some() {
                let icon = if self.reorder_lane().is_some() {
                    egui::CursorIcon::Grabbing
                } else {
                    egui::CursorIcon::Grab
                };
                ui.ctx().set_cursor_icon(icon);
            }
        }

        // 按下：确定拖拽目标。
        if pressed {
            if let Some(p) = latest {
                // 拖动柄：开始整行拖动（不打断选区）。
                if let Some(lane) = hit_lane_grip(layout, annotation.lanes.len(), p) {
                    self.drag = Drag::Reorder { lane };
                    log::info!("开始拖动车道 #{}（第 {} 行）", lane, lane + 1);
                }
                // 车道名列：该行没有时间区域，单击即取消之前选中的时间区域。
                else if hit_lane_name_cell(layout, annotation.lanes.len(), p).is_some() {
                    self.drag = Drag::None;
                    self.clear_selection_with_reason("车道名列");
                } else if let Some(p) = latest.filter(|p| layout.interactive(*p)) {
                    match self.hit_test(annotation, layout, position, p) {
                        Hit::Node { time } => {
                            // 节点优先于播放头：点击即跳转，不进入拖拽状态。
                            self.drag = Drag::None;
                            resp.seek = Some(time);
                            resp.pause_after_seek = true;
                            // 用户显式移动了播放指针：恢复视口自动跟随。
                            self.manual_pan = false;
                            log::info!("点击节点记号，seek 到 {:.3}s", time);
                        }
                        Hit::Seek { .. } => {
                            self.drag = Drag::Seek;
                            self.manual_pan = false;
                            let t = self.time_at(p.x, duration, layout);
                            self.preview_end = t;
                            resp.seek = Some(t);
                            resp.pause_after_seek = true;
                            self.last_seek_time = t;
                            self.seek_count = 1;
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
                            log::info!("选中区间 车道#{} 区间#{}", lane, index);
                        }
                        Hit::Blank { lane } => {
                            let raw = self.time_at(p.x, duration, layout);
                            let (t, hit) = self.time_at_snap(p.x, duration, layout, position);
                            self.drag = Drag::Create {
                                lane,
                                anchor: t,
                                press_x: p.x,
                            };
                            self.preview_end = t;
                            let range = self.clamped_range(annotation, lane, t, t, duration);
                            self.preview_range = range;
                            if let Some(hit) = hit {
                                log::info!(
                                    "新建起点吸附到 {:.3}s（原始 {:.3}s，偏差 {:.1}px）",
                                    hit.time,
                                    raw,
                                    hit.dist
                                );
                            }
                            // 空白处按下即取消之前选中的时间区域。
                            self.clear_selection_with_reason("车道行空白处");
                        }
                        Hit::None => {
                            self.drag = Drag::None;
                            self.clear_selection_with_reason("空白处");
                        }
                    }
                }
            }
        }

        // 拖拽过程（按下当帧不处理，避免端点跳变）。
        if down && !pressed {
            match self.drag {
                Drag::Seek => {
                    if let Some(p) = latest {
                        let t = self.time_at(p.x, duration, layout);
                        self.preview_end = t;
                        // 每帧都发 seek：播放头指针逐帧跟随鼠标。
                        // 取帧请求由后台取帧服务自行合并，不会因为请求变多而变慢。
                        resp.seek = Some(t);
                        resp.pause_after_seek = true;
                        self.last_seek_time = t;
                        self.seek_count += 1;
                    }
                }
                Drag::Create { lane, anchor, .. } => {
                    if let Some(p) = latest {
                        let (t, _hit) = self.time_at_snap(p.x, duration, layout, position);
                        // 只在鼠标时间变化时重新钳制，避免逐帧刷日志。
                        if (t - self.preview_end).abs() > f64::EPSILON {
                            let range = self.clamped_range(annotation, lane, anchor, t, duration);
                            self.preview_end = t;
                            self.preview_range = range;
                        }
                    }
                }
                Drag::Resize {
                    lane, index, edge, ..
                } => {
                    if let Some(p) = latest {
                        // 拖动端点同样参与吸附：拖到播放指针/节点记号附近就对齐过去。
                        let (t, _hit) = self.time_at_snap(p.x, duration, layout, position);
                        if apply_resize(
                            annotation,
                            lane,
                            index,
                            edge,
                            t,
                            min_interval_len(duration),
                        ) {
                            // 端点真的动了才算改动，否则未保存标记会漏掉。
                            resp.changed = true;
                        }
                        if let Drag::Resize { moved, .. } = &mut self.drag {
                            *moved = true;
                        }
                    }
                }
                Drag::Reorder { lane } => {
                    if let Some(p) = latest {
                        let target = lane_at_y(layout, annotation.lanes.len(), p.y);
                        if target != lane {
                            let from = lane;
                            if let Some(new_index) = annotation.move_lane(from, target) {
                                // 选中项与改名状态跟着车道一起挪。
                                if let Some((sel_lane, sel_index)) = self.selection {
                                    self.selection = Some((
                                        remap_lane_index(sel_lane, from, new_index),
                                        sel_index,
                                    ));
                                }
                                if let Some(edit) = self.edit_lane {
                                    self.edit_lane = Some(remap_lane_index(edit, from, new_index));
                                }
                                self.drag = Drag::Reorder { lane: new_index };
                                resp.changed = true;
                                resp.lane_reordered = true;
                                log::info!(
                                    "车道 #{} 拖到第 {} 行（当前共 {} 行）",
                                    from,
                                    new_index + 1,
                                    annotation.lanes.len()
                                );
                            }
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
                    let mut snap_hit = None;
                    if let Some(p) = latest {
                        let raw = self.time_at(p.x, duration, layout);
                        let (t, hit) = self.time_at_snap(p.x, duration, layout, position);
                        end = t;
                        release_x = p.x;
                        snap_hit = hit.map(|h| (h.time, raw, h.dist));
                    }
                    let moved = (release_x - press_x).abs();
                    if !is_drag_enough(moved) {
                        log::info!(
                            "空白处单击（位移 {:.1}px < {:.1}px），不创建区间，选中已取消",
                            moved,
                            CLICK_THRESHOLD_PX
                        );
                    } else {
                        let min_len = min_interval_len(duration);
                        // 数据层按 anchor/mouse 钳制重叠，并保证最小长度。
                        if let Some(index) = annotation.add_interval(lane, anchor, end, min_len) {
                            resp.changed = true;
                            let iv = annotation.lanes[lane].intervals[index];
                            log::info!(
                                "新建区间 车道#{} [{:.3}, {:.3}]（最小长度 {:.3}s）",
                                lane,
                                iv.start,
                                iv.end,
                                min_len
                            );
                            if let Some((snap_time, raw, dist)) = snap_hit {
                                log::info!(
                                    "新建终点吸附到 {:.3}s（原始 {:.3}s，偏差 {:.1}px）",
                                    snap_time,
                                    raw,
                                    dist
                                );
                            }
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
                            let raw = self.time_at(p.x, duration, layout);
                            let (t, hit) = self.time_at_snap(p.x, duration, layout, position);
                            if apply_resize(
                                annotation,
                                lane,
                                index,
                                edge,
                                t,
                                min_interval_len(duration),
                            ) {
                                resp.changed = true;
                            }
                            if let Some(hit) = hit {
                                log::info!(
                                    "区间端点吸附到 {:.3}s（原始 {:.3}s，偏差 {:.1}px）",
                                    hit.time,
                                    raw,
                                    hit.dist
                                );
                            }
                        }
                        log::info!("区间调整完成 车道#{} 区间#{}", lane, index);
                    }
                    self.drag = Drag::None;
                }
                Drag::Seek => {
                    // 松开鼠标：补发最终位置，保证落点准确。
                    if let Some(p) = latest {
                        let t = self.time_at(p.x, duration, layout);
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
                    log::info!("拖动播放头结束：本次发起 {} 次 seek", self.seek_count);
                    self.drag = Drag::None;
                }
                Drag::Reorder { lane } => {
                    log::info!("车道拖动结束，最终停在第 {} 行", lane + 1);
                    self.drag = Drag::None;
                }
                Drag::None => {}
            }
        }

        self.paint(ui, layout, annotation, duration, position);
    }

    /// 轨道区命中测试：节点 > 标尺 > 区间边缘 > 区间块 > 空白。
    fn hit_test(&self, annotation: &Annotation, layout: &Layout, position: f64, p: Pos2) -> Hit {
        let left = layout.track.left();
        let width = layout.track.width();

        // 标尺区：节点记号优先，其次才是播放头定位。
        if layout.ruler.contains(p) {
            if !layout.ruler_track.contains(p) {
                return Hit::None;
            }
            if let Some(time) = self.hit_node(p, layout) {
                return Hit::Node { time };
            }
            let hx = self.view.time_to_x(position, left, width);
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

        // 边缘优先于块体（只命中可见窗口内的边缘）。
        let mut best: Option<(f32, usize, Edge)> = None;
        for (i, iv) in annotation.lanes[lane].intervals.iter().enumerate() {
            let x0 = self.view.time_to_x(iv.start, left, width);
            let x1 = self.view.time_to_x(iv.end, left, width);
            if x1 - x0 <= 3.0 {
                continue;
            }
            for (x, edge) in [(x0, Edge::Start), (x1, Edge::End)] {
                if x < layout.track.left() - 0.5 || x > layout.track.right() + 0.5 {
                    continue;
                }
                let d = (p.x - x).abs();
                if d <= EDGE_PX && best.is_none_or(|b| d < b.0) {
                    best = Some((d, i, edge));
                }
            }
        }
        if let Some((_, index, edge)) = best {
            return Hit::Edge { lane, index, edge };
        }

        for (i, iv) in annotation.lanes[lane].intervals.iter().enumerate() {
            let x0 = self.view.time_to_x(iv.start, left, width);
            let x1 = self.view.time_to_x(iv.end, left, width);
            if p.x >= x0 && p.x <= x1 {
                return Hit::Body { lane, index: i };
            }
        }
        Hit::Blank { lane }
    }

    /// 标尺上的节点记号命中（返回节点时间）。
    fn hit_node(&self, p: Pos2, layout: &Layout) -> Option<f64> {
        let top = layout.ruler.top() + NODE_MARK_TOP;
        if p.y < top || p.y > top + NODE_MARK_H {
            return None;
        }
        let mut best: Option<(f32, f64)> = None;
        for &node in &self.nodes {
            let x =
                self.view
                    .time_to_x(node, layout.ruler_track.left(), layout.ruler_track.width());
            if x < layout.ruler_track.left() - NODE_HIT_PX
                || x > layout.ruler_track.right() + NODE_HIT_PX
            {
                continue;
            }
            let d = (p.x - x).abs();
            if d <= NODE_HIT_PX && best.is_none_or(|b| d < b.0) {
                best = Some((d, node));
            }
        }
        best.map(|(_, node)| node)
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
            // 刻度间隔按可见跨度选择，而不是视频总时长。
            let step = choose_step(self.view.span(), width);
            let bottom = layout.ruler.bottom();
            painter.line_segment(
                [
                    pos2(layout.ruler_track.left(), bottom),
                    pos2(layout.ruler_track.right(), bottom),
                ],
                vis.noninteractive().bg_stroke,
            );
            let first = (self.view.start / step).ceil() as i64;
            let last = (self.view.end / step).floor() as i64;
            for i in first..=last {
                let t = i as f64 * step;
                let x = self.view.time_to_x(t, left, width);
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
            // 节点记号：画在刻度之上、播放头之下。
            self.paint_nodes(ui, layout);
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

        // 区间块（选中的块比其它块大一圈）。
        {
            let painter = ui.painter_at(layout.lanes);
            for (i, lane) in annotation.lanes.iter().enumerate() {
                let row = lane_row(layout, i);
                for (j, iv) in lane.intervals.iter().enumerate() {
                    let selected = self.selection == Some((i, j));
                    let x0 = self.view.time_to_x(iv.start, left, width);
                    let x1 = self.view.time_to_x(iv.end, left, width);
                    let x0 = x0.clamp(layout.track.left(), layout.track.right());
                    let x1 = x1.clamp(layout.track.left(), layout.track.right());
                    if x1 <= x0 {
                        continue;
                    }
                    let block = block_rect_for(x0, x1, row, selected);
                    painter.rect_filled(block, 3.0, lane.color);
                    let stroke = if selected {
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
            if let Drag::Create { lane, .. } = self.drag {
                let row = lane_row(layout, lane);
                // 预览显示钳制后的合法范围（与最终写入一致）。
                let (s, e) = self.preview_range;
                let x0 = self.view.time_to_x(s, left, width);
                let x1 = self.view.time_to_x(e, left, width);
                let block = block_rect(x0.min(x1), x0.max(x1), row);
                // 空隙放不下最小长度时最终不会创建，预览改用警示色。
                let blocked = (e - s) < min_interval_len(duration);
                let color = if blocked {
                    Color32::from_rgb(230, 90, 90)
                } else {
                    annotation
                        .lanes
                        .get(lane)
                        .map(|l| l.color)
                        .unwrap_or(Color32::WHITE)
                };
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
                // 实时区间读数：钳制后的起点 → 终点，位置钳制在轨道内。
                let text = if blocked {
                    format!("{:.3}s → {:.3}s（空间不足，无法创建）", s, e)
                } else {
                    format!("{:.3}s → {:.3}s", s, e)
                };
                let font = FontId::proportional(11.0);
                let x = readout_x(block, layout.track, label_width(ui, &text, &font));
                painter.text(
                    pos2(x, row.top() + 2.0),
                    Align2::LEFT_TOP,
                    text,
                    font,
                    Color32::WHITE,
                );
            }
            // 调整端点时的实时读数（跟随当前区间的实时几何位置）。
            if let Drag::Resize { lane, index, .. } = self.drag {
                if let Some(iv) = annotation
                    .lanes
                    .get(lane)
                    .and_then(|l| l.intervals.get(index))
                {
                    let row = lane_row(layout, lane);
                    let x0 = self.view.time_to_x(iv.start, left, width);
                    let x1 = self.view.time_to_x(iv.end, left, width);
                    let block = block_rect(x0.min(x1), x0.max(x1), row);
                    let text = format!("{:.3}s → {:.3}s", iv.start, iv.end);
                    let font = FontId::proportional(11.0);
                    let x = readout_x(block, layout.track, label_width(ui, &text, &font));
                    painter.text(
                        pos2(x, row.top() + 2.0),
                        Align2::LEFT_TOP,
                        text,
                        font,
                        Color32::WHITE,
                    );
                }
            }
        }

        // 播放头指针与竖线。
        {
            let painter = ui.painter();
            let hx = self
                .view
                .time_to_x(position, left, width)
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

        // 横向滚动条（按钮行内）：无内容可滚动时不画滑块，但保留占位区域。
        {
            let painter = ui.painter_at(layout.hscroll);
            painter.rect_filled(layout.hscroll, 2.0, vis.extreme_bg_color);
            if self.zoom > 1.0 {
                let thumb = hscroll_thumb(layout.hscroll, &self.view, duration);
                let fill = if self.hscroll_dragging {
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
    }

    /// 绘制标尺上的节点记号（橙色菱形）。
    fn paint_nodes(&self, ui: &egui::Ui, layout: &Layout) {
        if self.nodes.is_empty() {
            return;
        }
        let painter = ui.painter_at(layout.ruler);
        let cy = layout.ruler.top() + NODE_MARK_TOP + NODE_MARK_H * 0.5;
        let half = NODE_MARK_H * 0.5;
        for &node in &self.nodes {
            let x =
                self.view
                    .time_to_x(node, layout.ruler_track.left(), layout.ruler_track.width());
            if x < layout.ruler_track.left() - half || x > layout.ruler_track.right() + half {
                continue;
            }
            painter.add(Shape::convex_polygon(
                vec![
                    pos2(x, cy - half),
                    pos2(x + half, cy),
                    pos2(x, cy + half),
                    pos2(x - half, cy),
                ],
                NODE_COLOR,
                Stroke::new(1.0, Color32::WHITE),
            ));
        }
    }

    /// 提交车道名：Esc 取消时还原，否则按规则规范化（去空白、空名回退默认名、重名加后缀）。
    fn commit_lane_name(&mut self, annotation: &mut Annotation, lane: usize) {
        if lane >= annotation.lanes.len() {
            return;
        }
        let revert = self.edit_lane == Some(lane) && self.edit_escape;
        if revert {
            let original = self.edit_original.clone();
            annotation.lanes[lane].name = original.clone();
            log::info!("取消车道 #{} 改名，还原为 {}", lane, original);
        } else {
            let raw = annotation.lanes[lane].name.clone();
            annotation.rename_lane(lane, &raw);
        }
        if self.edit_lane == Some(lane) {
            self.edit_lane = None;
            self.edit_original.clear();
            self.edit_escape = false;
        }
    }
}

/// 命中车道名列（左侧名字区域）所在的行，返回车道下标。
fn hit_lane_name_cell(layout: &Layout, lane_count: usize, p: Pos2) -> Option<usize> {
    if !layout.lanes.contains(p) || p.x >= layout.track.left() {
        return None;
    }
    let local_y = p.y - layout.lanes.top() + layout.scroll_y;
    if local_y < 0.0 {
        return None;
    }
    let row = (local_y / LANE_H).floor() as usize;
    (row < lane_count).then_some(row)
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

/// 车道名左侧拖动柄的矩形（按纵向滚动偏移定位）。
fn lane_grip(layout: &Layout, lane: usize) -> Rect {
    Rect::from_min_size(
        layout.lanes.min + Vec2::new(0.0, lane as f32 * LANE_H - layout.scroll_y),
        Vec2::new(GRIP_W, LANE_H),
    )
}

/// 命中车道名左侧的拖动柄，返回车道下标。
fn hit_lane_grip(layout: &Layout, lane_count: usize, p: Pos2) -> Option<usize> {
    if !layout.lanes.contains(p) {
        return None;
    }
    let x = p.x - layout.lanes.left();
    if x < 0.0 || x >= GRIP_W {
        return None;
    }
    let local_y = p.y - layout.lanes.top() + layout.scroll_y;
    if local_y < 0.0 {
        return None;
    }
    let row = (local_y / LANE_H).floor() as usize;
    (row < lane_count).then_some(row)
}

/// 纵坐标对应的车道行下标；超出范围时钳制到首尾。
fn lane_at_y(layout: &Layout, lane_count: usize, y: f32) -> usize {
    if lane_count == 0 {
        return 0;
    }
    let local_y = y - layout.lanes.top() + layout.scroll_y;
    let row = (local_y / LANE_H).floor();
    if row < 0.0 {
        return 0;
    }
    (row as usize).min(lane_count - 1)
}

/// 车道从 `from` 移到 `to` 后，旧下标对应的新下标。
fn remap_lane_index(old: usize, from: usize, to: usize) -> usize {
    if old == from {
        return to;
    }
    if from < to {
        // 向下移动：中间的车道整体上移一行。
        if old > from && old <= to {
            return old - 1;
        }
    } else if old >= to && old < from {
        // 向上移动：中间的车道整体下移一行。
        return old + 1;
    }
    old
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

/// 横向滚动条滑块矩形：左边距按视口起点比例，宽度按可见跨度比例。
fn hscroll_thumb(track: Rect, view: &Viewport, duration: f64) -> Rect {
    let d = if duration > 0.0 { duration } else { 1.0 };
    let left = track.left() + (view.start / d) as f32 * track.width();
    let w = (view.span() / d) as f32 * track.width();
    Rect::from_min_size(
        pos2(left, track.top()),
        Vec2::new(
            w.clamp(HSCROLL_THUMB_MIN_W.min(track.width()), track.width()),
            track.height(),
        ),
    )
}

/// 横向滚动条滑块左边缘对应的视口起点（秒）。
fn hscroll_start_at(track: Rect, x: f32, duration: f64) -> f64 {
    if track.width() <= 0.0 {
        return 0.0;
    }
    let d = if duration > 0.0 { duration } else { 1.0 };
    (((x - track.left()) / track.width()) as f64 * d).max(0.0)
}

/// 区间块矩形：两端各留一点间隙。
fn block_rect(x0: f32, x1: f32, row: Rect) -> Rect {
    let a = x0 + BLOCK_GAP;
    let b = (x1 - BLOCK_GAP).max(a + 1.0);
    Rect::from_min_max(pos2(a, row.top() + 4.0), pos2(b, row.bottom() - 4.0))
}

/// 区间块矩形：选中的块向外扩张一圈，且不越过车道行边界。
fn block_rect_for(x0: f32, x1: f32, row: Rect, selected: bool) -> Rect {
    let base = block_rect(x0, x1, row);
    if !selected {
        return base;
    }
    let top = (base.top() - SELECTED_GROW).max(row.top());
    let bottom = (base.bottom() + SELECTED_GROW).min(row.bottom());
    Rect::from_min_max(
        pos2(base.left() - SELECTED_GROW, top),
        pos2(base.right() + SELECTED_GROW, bottom),
    )
}

/// 读数 x 坐标：跟随块的左边缘，但永远钳制在轨道矩形内。
fn readout_x(block: Rect, track: Rect, text_w: f32) -> f32 {
    let max_x = track.right() - text_w - READOUT_GAP;
    if max_x < track.left() {
        // 文本比轨道还宽：贴轨道左边缘。
        return track.left();
    }
    (block.left() + READOUT_GAP).clamp(track.left(), max_x)
}

/// 拖动端点：只改被拖动的一端，且不越过另一端；最小长度由数据层保证。
fn apply_resize(
    annotation: &mut Annotation,
    lane: usize,
    index: usize,
    edge: Edge,
    t: f64,
    min_len: f64,
) -> bool {
    let Some(iv) = annotation
        .lanes
        .get(lane)
        .and_then(|l| l.intervals.get(index))
        .copied()
    else {
        return false;
    };
    let (mut start, mut end) = (iv.start, iv.end);
    match edge {
        Edge::Start => start = t.min(end),
        Edge::End => end = t.max(start),
    }
    let before = (iv.start, iv.end);
    annotation.resize_interval(lane, index, start, end, min_len);
    let Some(after) = annotation
        .lanes
        .get(lane)
        .and_then(|l| l.intervals.get(index))
        .copied()
    else {
        return false;
    };
    let changed = (after.start - before.0).abs() > f64::EPSILON
        || (after.end - before.1).abs() > f64::EPSILON;
    if changed {
        log::info!(
            "区间调整 车道#{} 区间#{}：[{:.3}, {:.3}] → [{:.3}, {:.3}]（长度 {:.3}s，最小 {:.3}s）",
            lane,
            index,
            before.0,
            before.1,
            after.start,
            after.end,
            after.end - after.start,
            min_len
        );
    }
    changed
}

/// 位移是否足以判定为拖拽（而非单击）。
fn is_drag_enough(dx: f32) -> bool {
    dx.abs() >= CLICK_THRESHOLD_PX
}

/// 按可见跨度与可用宽度选择不重叠的标尺刻度间隔。
fn choose_step(span: f64, width: f32) -> f64 {
    let s = if span > 0.0 { span } else { 1.0 };
    let w = width.max(1.0) as f64;
    for &step in RULER_STEPS.iter() {
        if step / s * w >= MIN_LABEL_PX as f64 {
            return step;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用视频时长（秒）。
    const TEST_DURATION: f64 = 20.0;
    /// 测试用屏幕宽度（px）。
    const TEST_SCREEN_W: f32 = 800.0;

    /// 构造一个带 Alt 修饰键的滚轮事件。
    fn wheel_event(delta: f32) -> egui::Event {
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, delta),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers {
                alt: true,
                ..Default::default()
            },
        }
    }

    /// 构造一个鼠标按键事件。
    fn pointer_button(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        }
    }

    /// 驱动一帧时间轴交互，返回时间轴区域与交互结果。
    fn run_frame(
        ctx: &egui::Context,
        timeline: &mut Timeline,
        annotation: &mut Annotation,
        events: Vec<egui::Event>,
        interactive: bool,
    ) -> (Rect, TimelineResponse) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(TEST_SCREEN_W, 600.0),
            )),
            events,
            ..Default::default()
        };
        let mut area = Rect::ZERO;
        let mut resp = TimelineResponse::default();
        let out = ctx.run_pass(input, |ctx| {
            ctx.root_ui(|ui| {
                resp = timeline.show(ui, annotation, TEST_DURATION, 0.0, interactive);
                area = ui.min_rect();
            });
        });
        out.drop_without_applying_deltas();
        (area, resp)
    }

    /// 驱动一帧时间轴交互，收集 seek 事件，并返回时间轴区域。
    fn run_timeline_frame(
        ctx: &egui::Context,
        timeline: &mut Timeline,
        annotation: &mut Annotation,
        seeks: &mut Vec<f64>,
        events: Vec<egui::Event>,
    ) -> Rect {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(TEST_SCREEN_W, 600.0),
            )),
            events,
            ..Default::default()
        };
        let mut area = Rect::ZERO;
        let out = ctx.run_pass(input, |ctx| {
            ctx.root_ui(|ui| {
                let resp = timeline.show(ui, annotation, TEST_DURATION, 0.0, true);
                if let Some(t) = resp.seek {
                    seeks.push(t);
                }
                area = ui.min_rect();
            });
        });
        out.drop_without_applying_deltas();
        area
    }

    /// 驱动一帧时间轴交互（指定播放指针位置），收集 seek 事件。
    fn run_timeline_frame_at(
        ctx: &egui::Context,
        timeline: &mut Timeline,
        annotation: &mut Annotation,
        seeks: &mut Vec<f64>,
        events: Vec<egui::Event>,
        position: f64,
    ) -> Rect {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(TEST_SCREEN_W, 600.0),
            )),
            events,
            ..Default::default()
        };
        let mut area = Rect::ZERO;
        let out = ctx.run_pass(input, |ctx| {
            ctx.root_ui(|ui| {
                let resp = timeline.show(ui, annotation, TEST_DURATION, position, true);
                if let Some(t) = resp.seek {
                    seeks.push(t);
                }
                area = ui.min_rect();
            });
        });
        out.drop_without_applying_deltas();
        area
    }

    /// 测量一帧时间轴占用的区域，并返回该帧绘制的形状。
    fn measured_shapes(
        ctx: &egui::Context,
        timeline: &mut Timeline,
        annotation: &mut Annotation,
    ) -> (Rect, Vec<egui::epaint::Shape>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(TEST_SCREEN_W, 600.0),
            )),
            ..Default::default()
        };
        let mut area = Rect::ZERO;
        let mut out = ctx.run_pass(input, |ctx| {
            ctx.root_ui(|ui| {
                timeline.show(ui, annotation, TEST_DURATION, 0.0, true);
                area = ui.min_rect();
            });
        });
        let shapes = out.shapes.drain(..).map(|cs| cs.shape).collect();
        out.drop_without_applying_deltas();
        (area, shapes)
    }

    #[test]
    fn viewport_time_x_round_trip() {
        let view = Viewport {
            start: 10.0,
            end: 30.0,
        };
        let (left, width) = (92.0f32, 640.0f32);
        for t in [10.0, 10.5, 15.0, 29.9, 30.0] {
            let x = view.time_to_x(t, left, width);
            let back = view.x_to_time(x, left, width);
            assert!((back - t).abs() < 0.01, "t={} back={}", t, back);
        }
    }

    #[test]
    fn viewport_full_round_trip() {
        let view = Viewport::full(120.0);
        let (left, width) = (92.0f32, 640.0f32);
        assert_eq!(view.start, 0.0);
        assert_eq!(view.end, 120.0);
        for t in [0.0, 1.0, 59.0, 118.0, 120.0] {
            let x = view.time_to_x(t, left, width);
            let back = view.x_to_time(x, left, width);
            assert!((back - t).abs() < 0.01, "t={} back={}", t, back);
        }
    }

    #[test]
    fn viewport_clamp_to_duration() {
        let mut view = Viewport {
            start: -5.0,
            end: 500.0,
        };
        view.clamp_to(100.0);
        assert_eq!(view.start, 0.0);
        assert_eq!(view.end, 100.0);
        let mut bad = Viewport {
            start: 50.0,
            end: 10.0,
        };
        bad.clamp_to(100.0);
        assert!(bad.end >= bad.start, "钳制后 start 必须不大于 end");
    }

    #[test]
    fn zero_duration_viewport_is_finite() {
        let view = Viewport::full(0.0);
        let x = view.time_to_x(5.0, 0.0, 100.0);
        assert!(x.is_finite());
        let t = view.x_to_time(50.0, 0.0, 100.0);
        assert!(t.is_finite());
    }

    #[test]
    fn zero_width_viewport_is_finite() {
        let view = Viewport::full(10.0);
        let t = view.x_to_time(10.0, 0.0, 0.0);
        assert!(t.is_finite());
        let x = view.time_to_x(1.0, 0.0, 0.0);
        assert!(x.is_finite());
    }

    #[test]
    fn choose_step_keeps_labels_apart() {
        for &(span, width) in &[(60.0, 100.0), (600.0, 800.0), (3600.0, 1000.0)] {
            let step = choose_step(span, width);
            assert!(step > 0.0);
            assert!(step / span * width as f64 >= MIN_LABEL_PX as f64 - 0.001);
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

    /// 构造一个按键事件。
    fn key_event(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        }
    }

    /// 车道名输入框的屏幕坐标（点在文字右侧，保证光标落在末尾）。
    fn lane_name_pos(timeline: &Timeline, area: Rect, lane: usize) -> egui::Pos2 {
        let layout = timeline.build_layout(area, &Metrics::of(lane + 1));
        let cell = lane_name_cell(&layout, lane);
        egui::pos2(cell.left() + 60.0, cell.center().y)
    }

    /// 单击车道名输入框（按下 + 释放 + 一帧稳定）。
    fn focus_lane_name(
        ctx: &egui::Context,
        timeline: &mut Timeline,
        annotation: &mut Annotation,
        pos: egui::Pos2,
    ) {
        run_frame(
            ctx,
            timeline,
            annotation,
            vec![pointer_button(pos, true)],
            true,
        );
        run_frame(
            ctx,
            timeline,
            annotation,
            vec![pointer_button(pos, false)],
            true,
        );
        run_frame(ctx, timeline, annotation, vec![], true);
    }

    #[test]
    fn lane_name_is_directly_editable_without_double_click() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();

        let (area, _) = run_frame(&ctx, &mut timeline, &mut annotation, vec![], true);
        let pos = lane_name_pos(&timeline, area, 0);

        // 单击一次即可编辑：不需要双击这种没有提示的隐藏手势。
        focus_lane_name(&ctx, &mut timeline, &mut annotation, pos);

        // 输入新名字：车道名应立刻跟着变。
        let (_, resp) = run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![egui::Event::Text("clipA".to_string())],
            true,
        );
        assert!(
            annotation.lanes[0].name.contains("clipA"),
            "车道名没有跟着输入变化：{}",
            annotation.lanes[0].name
        );
        assert!(resp.changed, "改名没有标记为已修改");

        // 点到别处失焦即提交，名字保持不变。
        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(egui::pos2(600.0, 10.0), true)],
            true,
        );
        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(egui::pos2(600.0, 10.0), false)],
            true,
        );
        run_frame(&ctx, &mut timeline, &mut annotation, vec![], true);
        assert!(
            annotation.lanes[0].name.contains("clipA"),
            "失焦提交后车道名丢失：{}",
            annotation.lanes[0].name
        );
    }

    #[test]
    fn lane_name_escape_restores_original_name() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();

        let (area, _) = run_frame(&ctx, &mut timeline, &mut annotation, vec![], true);
        let pos = lane_name_pos(&timeline, area, 0);
        focus_lane_name(&ctx, &mut timeline, &mut annotation, pos);

        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![egui::Event::Text("临时".to_string())],
            true,
        );
        assert_ne!(annotation.lanes[0].name, "标注1", "输入没有生效");

        // Esc 放弃修改：下一帧失焦提交时还原为原名。
        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![key_event(egui::Key::Escape)],
            true,
        );
        run_frame(&ctx, &mut timeline, &mut annotation, vec![], true);
        assert_eq!(annotation.lanes[0].name, "标注1", "Esc 没有还原车道名");
    }

    #[test]
    fn dragging_playhead_follows_pointer_every_frame_and_lands_exactly() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        let mut seeks: Vec<f64> = Vec::new();

        let y = 10.0; // 标尺区域内
        let start_x = 150.0;
        let end_x = 400.0;

        // 按下播放头。
        let area = run_timeline_frame(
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

        // 连续移动 10 次：播放头要逐帧跟随，不能等鼠标停下才动。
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

        // 按下 1 次 + 移动 10 次 + 松开 1 次 = 12 次 seek。
        assert_eq!(seeks.len(), 12, "播放头没有逐帧跟随鼠标: {seeks:?}");
        // 每次 seek 都要跟着指针往前走。
        for pair in seeks.windows(2) {
            assert!(pair[1] > pair[0], "seek 位置没有跟随指针前进: {seeks:?}");
        }
        // 落点必须准确。
        let layout = timeline.build_layout(area, &Metrics::of(1));
        let expected = timeline
            .view
            .x_to_time(end_x, layout.track.left(), layout.track.width());
        let landed = seeks.last().copied().unwrap_or_default();
        assert!(
            (landed - expected).abs() < 0.05,
            "落点不准：实际 {landed:.3}s，期望 {expected:.3}s"
        );
    }

    #[test]
    fn timeline_height_is_capped_when_lanes_grow() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        for _ in 0..40 {
            annotation.add_lane();
        }
        let (area, _) = measured_shapes(&ctx, &mut timeline, &mut annotation);
        assert!(
            area.height() <= MAX_TIMELINE_H + 0.01,
            "车道过多时下方高度未受限：{} > {MAX_TIMELINE_H}",
            area.height()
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
            assert!(
                layout.btn.intersects(area),
                "按钮行在时间轴区域外：{layout:?}"
            );
            // 按钮行不与车道行重叠。
            assert!(
                layout.btn.top() >= layout.lanes.bottom() - 0.01,
                "按钮行压住车道行：{layout:?}"
            );
            // 横向滚动条位于按钮行内、轨道宽度范围，不与纵向滚动条重叠。
            assert!(
                layout.hscroll.top() >= layout.lanes.bottom() - 0.01,
                "横向滚动条压住车道区：{layout:?}"
            );
            assert!(
                layout.hscroll.right() <= layout.track.right() + 0.01,
                "横向滚动条越过轨道右边界：{layout:?}"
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
    fn editable_lane_name_stays_inside_left_column() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        annotation.lanes[0].name = "LaneA".to_string();
        let (area, shapes) = measured_shapes(&ctx, &mut timeline, &mut annotation);
        let layout = timeline.build_layout(area, &Metrics::of(1));

        // 左列内的输入框不能越过轨道左边界，否则会挡住时间轴的拖动与选中。
        let lane_row_rect = Rect::from_min_size(pos2(0.0, RULER_H), Vec2::new(NAME_COL_W, LANE_H));
        let mut checked = 0;
        for shape in &shapes {
            let rect = match shape {
                egui::epaint::Shape::Rect(r) => r.rect,
                egui::epaint::Shape::Text(t) => Rect::from_min_size(t.pos, t.galley.size()),
                _ => continue,
            };
            // 只看第一条车道行里的内容；横跨整行的底纹不属于左列内容。
            if rect.width() > NAME_COL_W || !lane_row_rect.intersects(rect) {
                continue;
            }
            checked += 1;
            assert!(
                rect.right() <= layout.track.left() + 0.5,
                "车道名输入框越过轨道左边界：{rect:?}"
            );
        }
        assert!(checked > 0, "没有找到车道名输入框绘制的图形");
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
        let area = run_timeline_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![egui::Event::PointerMoved(egui::pos2(x1, y))],
        );
        let layout = timeline.build_layout(area, &Metrics::of(1));
        let expected = timeline
            .view
            .x_to_time(x1, layout.track.left(), layout.track.width());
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
        run_timeline_frame(&ctx, &mut timeline, &mut annotation, &mut seeks, Vec::new());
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

    #[test]
    fn alt_wheel_zooms_in_only_over_timeline_area() {
        // 指针在标注区域内：alt+滚轮放大。
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        for _ in 0..40 {
            annotation.add_lane();
        }
        let (area, _) = run_frame(&ctx, &mut timeline, &mut annotation, Vec::new(), true);
        let inside = egui::pos2(area.center().x, area.top() + 5.0);
        let zoom_before = timeline.zoom;
        let scroll_before = timeline.scroll_y;
        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![
                egui::Event::ModifiersChanged(egui::Modifiers {
                    alt: true,
                    ..Default::default()
                }),
                egui::Event::PointerMoved(inside),
                wheel_event(1.0),
            ],
            true,
        );
        assert!(
            timeline.zoom > zoom_before,
            "标注区域上方的 alt+滚轮未放大：zoom={}",
            timeline.zoom
        );
        assert!(
            timeline.view.span() < TEST_DURATION,
            "放大后可见跨度应小于总时长：{}",
            timeline.view.span()
        );
        assert_eq!(
            timeline.scroll_y, scroll_before,
            "alt+滚轮不应同时触发纵向滚动"
        );

        // 指针在标注区域外：alt+滚轮无效。
        let ctx2 = egui::Context::default();
        let mut timeline2 = Timeline::new();
        let mut annotation2 = Annotation::new();
        annotation2.add_lane();
        let (area2, _) = run_frame(&ctx2, &mut timeline2, &mut annotation2, Vec::new(), true);
        let outside = egui::pos2(area2.center().x, area2.bottom() + 50.0);
        run_frame(
            &ctx2,
            &mut timeline2,
            &mut annotation2,
            vec![
                egui::Event::ModifiersChanged(egui::Modifiers {
                    alt: true,
                    ..Default::default()
                }),
                egui::Event::PointerMoved(outside),
                wheel_event(1.0),
            ],
            true,
        );
        assert_eq!(timeline2.zoom, 1.0, "指针不在标注区域时 alt+滚轮不应缩放");
    }

    #[test]
    fn zoom_never_below_one_and_span_never_exceeds_duration() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        let (area, _) = run_frame(&ctx, &mut timeline, &mut annotation, Vec::new(), true);
        let inside = egui::pos2(area.center().x, area.top() + 5.0);
        // 连续缩小：zoom 不得小于 1.0，可见跨度不得大于总时长。
        for _ in 0..12 {
            run_frame(
                &ctx,
                &mut timeline,
                &mut annotation,
                vec![
                    egui::Event::ModifiersChanged(egui::Modifiers {
                        alt: true,
                        ..Default::default()
                    }),
                    egui::Event::PointerMoved(inside),
                    wheel_event(-1.0),
                ],
                true,
            );
            assert!(timeline.zoom >= 1.0, "zoom 小于下限：{}", timeline.zoom);
            assert!(
                timeline.view.span() <= TEST_DURATION + f64::EPSILON,
                "可见跨度超过总时长：{}",
                timeline.view.span()
            );
        }
        assert_eq!(timeline.zoom, 1.0, "缩放应停在下限 1.0");
        assert_eq!(
            timeline.view.span(),
            TEST_DURATION,
            "zoom=1 时应覆盖整段时长"
        );
    }

    #[test]
    fn hscroll_thumb_maps_viewport_to_pixels() {
        let track = Rect::from_min_size(pos2(92.0, 500.0), Vec2::new(700.0, 24.0));
        let duration = 100.0;
        let view = Viewport {
            start: 25.0,
            end: 50.0,
        };
        let thumb = hscroll_thumb(track, &view, duration);
        // 滑块左边距 = 视口起点 / 总时长 * 轨道宽。
        assert!(
            (thumb.left() - (track.left() + 0.25 * track.width())).abs() < 0.01,
            "滑块左边距错误：{:?}",
            thumb
        );
        // 滑块宽度 = 可见跨度 / 总时长 * 轨道宽。
        assert!(
            (thumb.width() - 0.25 * track.width()).abs() < 0.01,
            "滑块宽度错误：{:?}",
            thumb
        );
        // 反向换算：滑块左边缘对应视口起点。
        let start = hscroll_start_at(track, thumb.left(), duration);
        assert!((start - 25.0).abs() < 0.01, "反向换算错误：{}", start);
    }

    #[test]
    fn clicking_blank_lane_clears_selection() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        annotation
            .add_interval(0, 2.0, 4.0, 0.1)
            .expect("新建区间失败");
        // 先选中该区间。
        timeline.selection = Some((0, 0));
        assert_eq!(timeline.selected(), Some((0, 0)));

        let (area, _) = run_frame(&ctx, &mut timeline, &mut annotation, Vec::new(), true);
        let layout = timeline.build_layout(area, &Metrics::of(1));
        // 点击远离已有区间的空白处。
        let y = layout.lanes.top() + LANE_H * 0.5;
        let x = layout.track.right() - 20.0;
        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(egui::pos2(x, y), true)],
            true,
        );
        assert_eq!(
            timeline.selected(),
            None,
            "点击车道行空白处应取消之前选中的时间区域"
        );
    }

    #[test]
    fn clicking_lane_name_column_clears_selection() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        annotation
            .add_interval(0, 2.0, 4.0, 0.1)
            .expect("新建区间失败");
        timeline.selection = Some((0, 0));

        let (area, _) = run_frame(&ctx, &mut timeline, &mut annotation, Vec::new(), true);
        let layout = timeline.build_layout(area, &Metrics::of(1));
        // 点击车道名列（名字区域，避开左侧的拖动柄）。
        let cell = lane_name_cell(&layout, 0);
        let pos = egui::pos2(cell.left() + GRIP_W + 10.0, cell.center().y);
        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(pos, true)],
            true,
        );
        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(pos, false)],
            true,
        );
        assert_eq!(
            timeline.selected(),
            None,
            "点击车道名列应取消之前选中的时间区域"
        );
    }

    #[test]
    fn selected_block_is_larger_than_unselected() {
        let row = Rect::from_min_size(pos2(0.0, RULER_H), Vec2::new(700.0, LANE_H));
        let plain = block_rect_for(100.0, 200.0, row, false);
        let selected = block_rect_for(100.0, 200.0, row, true);
        assert!(
            selected.width() > plain.width(),
            "选中的块应更宽：{} vs {}",
            selected.width(),
            plain.width()
        );
        assert!(
            selected.height() > plain.height(),
            "选中的块应更高：{} vs {}",
            selected.height(),
            plain.height()
        );
        // 不得压到相邻车道行。
        assert!(selected.top() >= row.top(), "选中的块越过车道行上边界");
        assert!(
            selected.bottom() <= row.bottom(),
            "选中的块越过车道行下边界"
        );
    }

    #[test]
    fn readout_x_stays_inside_track() {
        let track = Rect::from_min_size(pos2(92.0, RULER_H), Vec2::new(300.0, 200.0));
        let block = Rect::from_min_size(pos2(280.0, 40.0), Vec2::new(80.0, 20.0));
        let text_w = 120.0;
        let x = readout_x(block, track, text_w);
        assert!(x >= track.left(), "读数越出轨道左边界：{}", x);
        assert!(
            x + text_w <= track.right() + 0.01,
            "读数越出轨道右边界：{}",
            x + text_w
        );
        // 文本比轨道还宽：贴轨道左边缘。
        let wide = readout_x(block, track, track.width() * 2.0);
        assert_eq!(wide, track.left(), "超宽读数应贴轨道左边缘");
    }

    #[test]
    fn clicking_node_mark_seeks_to_node_time() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        timeline.add_node(5.0);
        assert_eq!(timeline.nodes(), &[5.0]);

        let (area, _) = run_frame(&ctx, &mut timeline, &mut annotation, Vec::new(), true);
        let layout = timeline.build_layout(area, &Metrics::of(1));
        let x = timeline
            .view
            .time_to_x(5.0, layout.track.left(), layout.track.width());
        let y = layout.ruler.top() + NODE_MARK_TOP + NODE_MARK_H * 0.5;
        let (_, resp) = run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(egui::pos2(x, y), true)],
            true,
        );
        assert_eq!(resp.seek, Some(5.0), "点击节点记号应跳转到该节点");
        assert!(resp.pause_after_seek, "节点跳转应先暂停");
        assert!(
            !matches!(timeline.drag, Drag::Seek),
            "点击节点记号不应进入播放头拖拽状态"
        );
    }

    #[test]
    fn nodes_are_sorted_and_clearable() {
        let mut timeline = Timeline::new();
        timeline.add_node(8.0);
        timeline.add_node(3.0);
        timeline.add_node(5.0);
        assert_eq!(timeline.nodes(), &[3.0, 5.0, 8.0]);
        timeline.clear_nodes();
        assert!(timeline.nodes().is_empty());
    }

    #[test]
    fn not_interactive_disables_seek_and_add_lane() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        let lanes_before = annotation.lanes.len();
        let (area, _) = run_frame(&ctx, &mut timeline, &mut annotation, Vec::new(), false);
        let layout = timeline.build_layout(area, &Metrics::of(lanes_before));

        // 拖动标尺不产生 seek。
        let x = layout.track.left() + 100.0;
        let y = layout.ruler.top() + 5.0;
        let (_, resp) = run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(egui::pos2(x, y), true)],
            false,
        );
        assert!(resp.seek.is_none(), "未载入视频时拖动标尺不应产生 seek");

        // 点击 "+" 不新增车道。
        let bx = layout.btn.left() + NAME_COL_W * 0.5;
        let by = layout.btn.top() + BTN_H * 0.5;
        let (_, resp2) = run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(egui::pos2(bx, by), true)],
            false,
        );
        assert!(!resp2.lane_added, "未载入视频时不应新增车道");
        assert_eq!(annotation.lanes.len(), lanes_before, "车道数量发生了变化");
    }

    #[test]
    fn new_interval_is_clamped_against_existing_interval() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        // 已有 [10s, 20s]。
        annotation
            .add_interval(0, 10.0, 20.0, 0.1)
            .expect("新建区间失败");

        let (area, _) = run_frame(&ctx, &mut timeline, &mut annotation, Vec::new(), true);
        let layout = timeline.build_layout(area, &Metrics::of(1));
        let left = layout.track.left();
        let width = layout.track.width();
        // 从 5s 拖到 15s：终点应被已有区域钳制到 10s。
        let x0 = timeline.view.time_to_x(5.0, left, width);
        let x1 = timeline.view.time_to_x(15.0, left, width);
        let y = layout.lanes.top() + LANE_H * 0.5;

        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(egui::pos2(x0, y), true)],
            true,
        );
        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![egui::Event::PointerMoved(egui::pos2(x1, y))],
            true,
        );
        // 拖动过程中的预览应显示钳制后的范围。
        assert!(
            (timeline.preview_range.1 - 10.0).abs() < 0.05,
            "预览终点未钳制到 10s：{:?}",
            timeline.preview_range
        );
        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(egui::pos2(x1, y), false)],
            true,
        );
        assert_eq!(annotation.lanes[0].intervals.len(), 2, "应新建一个区间");
        let created = annotation.lanes[0].intervals[0];
        assert!(
            (created.start - 5.0).abs() < 0.05 && (created.end - 10.0).abs() < 0.05,
            "新建区间未被钳制：{created:?}"
        );
    }

    #[test]
    fn resized_interval_keeps_minimum_length() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        annotation
            .add_interval(0, 5.0, 10.0, 0.5)
            .expect("新建区间失败");

        let (area, _) = run_frame(&ctx, &mut timeline, &mut annotation, Vec::new(), true);
        let layout = timeline.build_layout(area, &Metrics::of(1));
        let left = layout.track.left();
        let width = layout.track.width();
        let y = layout.lanes.top() + LANE_H * 0.5;
        // 拖动区间左边缘到起点附近：长度不能被拖成 0。
        let x_edge = timeline.view.time_to_x(5.0, left, width);
        let x_target = timeline.view.time_to_x(10.0, left, width);

        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(egui::pos2(x_edge, y), true)],
            true,
        );
        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![egui::Event::PointerMoved(egui::pos2(x_target, y))],
            true,
        );
        let iv = annotation.lanes[0].intervals[0];
        let min_len = min_interval_len(TEST_DURATION);
        assert!(
            iv.end - iv.start >= min_len - 1e-9,
            "区间被拖成了零长度：{iv:?}（最小 {min_len}）"
        );
    }

    #[test]
    fn dragging_edge_marks_document_changed() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        annotation
            .add_interval(0, 0.0, 10.0, min_interval_len(TEST_DURATION))
            .expect("新建区间失败");

        let (area, _) = run_frame(&ctx, &mut timeline, &mut annotation, Vec::new(), true);
        let layout = timeline.build_layout(area, &Metrics::of(1));
        let left = layout.track.left();
        let width = layout.track.width();
        let y = layout.lanes.top() + LANE_H * 0.5;
        let x_edge = timeline.view.time_to_x(10.0, left, width);
        let x_target = timeline.view.time_to_x(8.0, left, width);

        // 按下右边缘。
        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(egui::pos2(x_edge, y), true)],
            true,
        );
        // 拖动：必须置上 changed，否则未保存标记会漏掉这次改动。
        let (_, resp) = run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![egui::Event::PointerMoved(egui::pos2(x_target, y))],
            true,
        );
        assert!(resp.changed, "拖动区间边缘后没有标记文档已修改");
        let iv = annotation.lanes[0].intervals[0];
        assert!(iv.end < 10.0, "区间右边缘没有被拖动：{iv:?}");
    }

    /// 构造带吸附开启的时间轴，并返回轨道区布局。
    fn snap_timeline(
        ctx: &egui::Context,
        timeline: &mut Timeline,
        annotation: &mut Annotation,
        radius: f32,
    ) -> Layout {
        timeline.set_snap(true, radius);
        let (area, _) = run_frame(ctx, timeline, annotation, Vec::new(), true);
        timeline.build_layout(area, &Metrics::of(annotation.lanes.len()))
    }

    #[test]
    fn snap_hit_targets_playhead_and_nodes() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        timeline.add_node(5.0);
        let layout = snap_timeline(&ctx, &mut timeline, &mut annotation, 10.0);
        let left = layout.track.left();
        let width = layout.track.width();

        // 节点记号是吸附目标。
        let x_node = timeline.view.time_to_x(5.0, left, width);
        let hit = timeline
            .snap_hit(x_node + 4.0, &layout, 15.0)
            .expect("应吸附到节点记号");
        assert!((hit.time - 5.0).abs() < 1e-9, "吸附到了错误目标：{hit:?}");

        // 播放指针也是吸附目标。
        let x_playhead = timeline.view.time_to_x(15.0, left, width);
        let hit = timeline
            .snap_hit(x_playhead - 3.0, &layout, 15.0)
            .expect("应吸附到播放指针");
        assert!((hit.time - 15.0).abs() < 1e-9, "吸附到了错误目标：{hit:?}");

        // 超出半径不吸附。
        assert!(
            timeline.snap_hit(x_node + 20.0, &layout, 15.0).is_none(),
            "超出吸附半径时不应吸附"
        );
    }

    #[test]
    fn snap_hit_picks_the_closest_target() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        // 两个相距很近的节点记号。
        timeline.add_node(5.0);
        timeline.add_node(5.1);
        let layout = snap_timeline(&ctx, &mut timeline, &mut annotation, 10.0);
        let left = layout.track.left();
        let width = layout.track.width();
        let x_a = timeline.view.time_to_x(5.0, left, width);
        let x_b = timeline.view.time_to_x(5.1, left, width);

        // 鼠标更靠近 5.0s：应吸附到 5.0s。
        let hit = timeline
            .snap_hit(x_a - 2.0, &layout, 19.0)
            .expect("应命中最近的节点");
        assert!((hit.time - 5.0).abs() < 1e-9, "吸附目标不是最近的：{hit:?}");

        // 鼠标更靠近 5.1s：应吸附到 5.1s。
        let hit = timeline
            .snap_hit(x_b + 2.0, &layout, 19.0)
            .expect("应命中最近的节点");
        assert!((hit.time - 5.1).abs() < 1e-9, "吸附目标不是最近的：{hit:?}");
    }

    #[test]
    fn creating_interval_snaps_to_node_and_playhead() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        timeline.add_node(5.0);
        let layout = snap_timeline(&ctx, &mut timeline, &mut annotation, 10.0);
        let left = layout.track.left();
        let width = layout.track.width();
        let y = layout.lanes.top() + LANE_H * 0.5;
        // 故意偏离目标 4px（小于 10px 半径），应被吸附回去。
        let x0 = timeline.view.time_to_x(5.0, left, width) + 4.0;
        let x1 = timeline.view.time_to_x(15.0, left, width) - 4.0;
        let mut seeks: Vec<f64> = Vec::new();
        let position = 15.0;

        run_timeline_frame_at(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![pointer_button(egui::pos2(x0, y), true)],
            position,
        );
        run_timeline_frame_at(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![egui::Event::PointerMoved(egui::pos2(x1, y))],
            position,
        );
        assert!(
            (timeline.preview_range.0 - 5.0).abs() < 0.01,
            "预览起点未吸附到节点：{:?}",
            timeline.preview_range
        );
        assert!(
            (timeline.preview_range.1 - 15.0).abs() < 0.01,
            "预览终点未吸附到播放指针：{:?}",
            timeline.preview_range
        );
        run_timeline_frame_at(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![pointer_button(egui::pos2(x1, y), false)],
            position,
        );

        assert_eq!(annotation.lanes[0].intervals.len(), 1, "应新建一个时间区域");
        let iv = annotation.lanes[0].intervals[0];
        assert!(
            (iv.start - 5.0).abs() < 0.01 && (iv.end - 15.0).abs() < 0.01,
            "新建的时间区域没有吸附到目标：{iv:?}"
        );
    }

    #[test]
    fn dragging_interval_edge_snaps_to_playhead() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        annotation
            .add_interval(0, 5.0, 10.0, 0.5)
            .expect("新建区间失败");
        timeline.set_snap(true, 10.0);
        let (area, _) = run_frame(&ctx, &mut timeline, &mut annotation, Vec::new(), true);
        let layout = timeline.build_layout(area, &Metrics::of(1));
        let left = layout.track.left();
        let width = layout.track.width();
        let y = layout.lanes.top() + LANE_H * 0.5;
        // 播放指针在 15s；把右边缘拖到离它 4px 处（小于 10px 半径）。
        let x_edge = timeline.view.time_to_x(10.0, left, width);
        let x_target = timeline.view.time_to_x(15.0, left, width) + 4.0;
        let mut seeks: Vec<f64> = Vec::new();
        let position = 15.0;

        run_timeline_frame_at(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![pointer_button(egui::pos2(x_edge, y), true)],
            position,
        );
        run_timeline_frame_at(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![egui::Event::PointerMoved(egui::pos2(x_target, y))],
            position,
        );
        run_timeline_frame_at(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![pointer_button(egui::pos2(x_target, y), false)],
            position,
        );

        let iv = annotation.lanes[0].intervals[0];
        assert!(
            (iv.end - 15.0).abs() < 0.01,
            "右边缘没有吸附到播放指针：{iv:?}"
        );
    }

    #[test]
    fn dragging_interval_start_snaps_to_node_mark() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        annotation
            .add_interval(0, 20.0, 25.0, 0.5)
            .expect("新建区间失败");
        timeline.add_node(10.0);
        timeline.set_snap(true, 10.0);
        let (area, _) = run_frame(&ctx, &mut timeline, &mut annotation, Vec::new(), true);
        let layout = timeline.build_layout(area, &Metrics::of(1));
        let left = layout.track.left();
        let width = layout.track.width();
        let y = layout.lanes.top() + LANE_H * 0.5;
        // 把左边缘拖到节点记号（10s）附近。
        let x_edge = timeline.view.time_to_x(20.0, left, width);
        let x_target = timeline.view.time_to_x(10.0, left, width) - 4.0;
        let mut seeks: Vec<f64> = Vec::new();

        run_timeline_frame_at(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![pointer_button(egui::pos2(x_edge, y), true)],
            0.0,
        );
        run_timeline_frame_at(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![egui::Event::PointerMoved(egui::pos2(x_target, y))],
            0.0,
        );
        run_timeline_frame_at(
            &ctx,
            &mut timeline,
            &mut annotation,
            &mut seeks,
            vec![pointer_button(egui::pos2(x_target, y), false)],
            0.0,
        );

        let iv = annotation.lanes[0].intervals[0];
        assert!(
            (iv.start - 10.0).abs() < 0.01,
            "左边缘没有吸附到节点记号：{iv:?}"
        );
    }

    #[test]
    fn snap_off_keeps_raw_pointer_time() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        annotation.add_lane();
        timeline.add_node(5.0);
        // 吸附关闭：即使靠近节点也不应吸附。
        timeline.set_snap(false, 10.0);
        let (area, _) = run_frame(&ctx, &mut timeline, &mut annotation, Vec::new(), true);
        let layout = timeline.build_layout(area, &Metrics::of(1));
        let left = layout.track.left();
        let width = layout.track.width();
        let y = layout.lanes.top() + LANE_H * 0.5;
        let x0 = timeline.view.time_to_x(5.0, left, width) + 4.0;
        let x1 = timeline.view.time_to_x(8.0, left, width);

        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(egui::pos2(x0, y), true)],
            true,
        );
        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![egui::Event::PointerMoved(egui::pos2(x1, y))],
            true,
        );
        let raw = timeline
            .view
            .x_to_time(x0, layout.track.left(), layout.track.width());
        assert!(
            (timeline.preview_range.0 - raw).abs() < 0.01,
            "吸附关闭时起点仍被改动：{:?}（原始 {:.3}s）",
            timeline.preview_range,
            raw
        );
    }

    #[test]
    fn remap_lane_index_follows_moves() {
        // 车道 0 向下移到 2：中间两行整体上移。
        assert_eq!(remap_lane_index(0, 0, 2), 2);
        assert_eq!(remap_lane_index(1, 0, 2), 0);
        assert_eq!(remap_lane_index(2, 0, 2), 1);
        assert_eq!(remap_lane_index(3, 0, 2), 3);
        // 车道 2 向上移到 0：中间两行整体下移。
        assert_eq!(remap_lane_index(2, 2, 0), 0);
        assert_eq!(remap_lane_index(0, 2, 0), 1);
        assert_eq!(remap_lane_index(1, 2, 0), 2);
        assert_eq!(remap_lane_index(3, 2, 0), 3);
    }

    #[test]
    fn lane_grip_hit_test_only_hits_left_strip() {
        let timeline = Timeline::new();
        let metrics = Metrics::of(3);
        let area = Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(TEST_SCREEN_W, metrics.total_h));
        let layout = timeline.build_layout(area, &metrics);
        let row0 = lane_row(&layout, 0);
        // 拖动柄在左列最左侧的窄条内。
        assert_eq!(
            hit_lane_grip(&layout, 3, pos2(row0.left() + 4.0, row0.center().y)),
            Some(0)
        );
        // 车道名区域不是拖动柄。
        assert_eq!(
            hit_lane_grip(
                &layout,
                3,
                pos2(row0.left() + GRIP_W + 10.0, row0.center().y)
            ),
            None
        );
        // 第二行同样命中。
        let row1 = lane_row(&layout, 1);
        assert_eq!(
            hit_lane_grip(&layout, 3, pos2(row1.left() + 4.0, row1.center().y)),
            Some(1)
        );
    }

    #[test]
    fn dragging_lane_grip_reorders_rows() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        for _ in 0..3 {
            annotation.add_lane();
        }
        annotation.lanes[0].name = "A".to_string();
        annotation.lanes[1].name = "B".to_string();
        annotation.lanes[2].name = "C".to_string();

        let metrics = Metrics::of(annotation.lanes.len());
        let area = Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(TEST_SCREEN_W, metrics.total_h));
        let layout = timeline.build_layout(area, &metrics);
        let grip0 = lane_grip(&layout, 0);
        let grip2 = lane_grip(&layout, 2);

        // 按下第一行的拖动柄，再拖到第三行。
        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(grip0.center(), true)],
            true,
        );
        let (_, resp) = run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![egui::Event::PointerMoved(grip2.center())],
            true,
        );
        assert!(resp.lane_reordered, "拖动车道没有产生重排");
        assert!(resp.changed, "重排必须算作内容变化");
        assert_eq!(annotation.lanes[2].name, "A", "第一行应移到第三行");
        assert_eq!(annotation.lanes[0].name, "B", "第二行应上移到第一行");
        assert_eq!(annotation.lanes[1].name, "C", "第三行应上移到第二行");

        // 松开鼠标后结束拖动。
        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(grip2.center(), false)],
            true,
        );
        assert!(timeline.reorder_lane().is_none(), "松开后仍在拖动状态");
    }

    #[test]
    fn dragging_lane_grip_keeps_selection_on_same_lane() {
        let ctx = egui::Context::default();
        let mut timeline = Timeline::new();
        let mut annotation = Annotation::new();
        for _ in 0..3 {
            annotation.add_lane();
        }
        annotation.lanes[0].name = "A".to_string();
        annotation.lanes[1].name = "B".to_string();
        annotation.lanes[2].name = "C".to_string();
        // 选中第二行的某个区间。
        timeline.selection = Some((1, 0));

        let metrics = Metrics::of(annotation.lanes.len());
        let area = Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(TEST_SCREEN_W, metrics.total_h));
        let layout = timeline.build_layout(area, &metrics);
        let grip1 = lane_grip(&layout, 1);
        let grip2 = lane_grip(&layout, 2);

        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![pointer_button(grip1.center(), true)],
            true,
        );
        run_frame(
            &ctx,
            &mut timeline,
            &mut annotation,
            vec![egui::Event::PointerMoved(grip2.center())],
            true,
        );
        // 第二行被拖到第三行，选中项应跟着走到第三行。
        assert_eq!(timeline.selected(), Some((2, 0)));
    }
}
