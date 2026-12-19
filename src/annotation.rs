//! 标注数据模型：车道、时间区间，以及 YAML 序列化输出。

use egui::Color32;
use serde::Deserialize;

/// 时间区间（秒）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Interval {
    /// 起点秒。
    pub start: f64,
    /// 终点秒。
    pub end: f64,
}

/// 标注车道：一条命名色轨及其区间集合。
#[derive(Debug, Clone)]
pub struct Lane {
    /// 车道名，默认 `标注N`。
    pub name: String,
    /// 车道固定颜色。
    pub color: Color32,
    /// 区间列表，按 start 升序且互不重叠。
    pub intervals: Vec<Interval>,
}

/// 全部标注文档。
#[derive(Debug, Clone, Default)]
pub struct Annotation {
    /// 车道列表，顺序即插入顺序。
    pub lanes: Vec<Lane>,
}

/// 去重叠操作的统计结果。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DedupReport {
    /// 被基准完全覆盖而删除的区间数。
    pub removed: usize,
    /// 被基准切成两段的区间数。
    pub split: usize,
    /// 被基准裁短（仍是单段）的区间数。
    pub trimmed: usize,
    /// 裁剪后长度过小被丢弃的片段数。
    pub dropped: usize,
}

impl DedupReport {
    /// 是否发生了任何改动。
    pub fn is_noop(&self) -> bool {
        self.removed + self.split + self.trimmed + self.dropped == 0
    }
}

/// YAML 文档骨架（内部用，不对外暴露）。
#[derive(Deserialize)]
struct YamlDoc {
    #[serde(default)]
    video: String,
    #[serde(default)]
    lanes: Vec<YamlLane>,
}

/// YAML 车道骨架（内部用，不对外暴露）。
#[derive(Deserialize)]
struct YamlLane {
    #[serde(default)]
    name: Option<String>,
    /// 车道颜色（十六进制，如 `#e41a1c`）；旧文件没有该字段时按行号推导。
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    intervals: Vec<Vec<f64>>,
}

/// 颜色转为文件里的十六进制文本（如 `#e41a1c`）。
fn color_to_hex(color: Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r(), color.g(), color.b())
}

/// 解析文件里的十六进制颜色；格式非法时返回 None。
fn color_from_hex(text: &str) -> Option<Color32> {
    let hex = text.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color32::from_rgb(r, g, b))
}

/// 区间最小长度（秒）：min(视频时长/1000, 1.0)；时长非法时取 1.0。
pub fn min_interval_len(duration: f64) -> f64 {
    if !duration.is_finite() || duration <= 0.0 {
        return 1.0;
    }
    (duration / 1000.0).min(1.0)
}

/// 计算新建区间的合法起止时间：在 anchor 与 mouse 之间取，并避开同车道已有区间。
pub fn clamp_new_range(intervals: &[Interval], anchor: f64, mouse: f64) -> (f64, f64) {
    let (anchor, mouse) = if anchor.is_finite() && mouse.is_finite() {
        (anchor, mouse)
    } else {
        log::warn!("新建区间参数非法（anchor={anchor}，mouse={mouse}），按 0 处理");
        (0.0, 0.0)
    };
    let mut sorted = intervals.to_vec();
    sorted.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    // anchor 落在已有区间内部：以该区间的边界作为新区间的起点或终点。
    if let Some(idx) = sorted
        .iter()
        .position(|iv| anchor > iv.start && anchor < iv.end)
    {
        let cur = sorted[idx];
        let (s, e) = if mouse >= anchor {
            let next_start = sorted
                .get(idx + 1)
                .map(|n| n.start)
                .unwrap_or(f64::INFINITY);
            (cur.end, mouse.min(next_start).max(cur.end))
        } else {
            let prev_end = idx
                .checked_sub(1)
                .and_then(|p| sorted.get(p))
                .map(|p| p.end)
                .unwrap_or(f64::NEG_INFINITY);
            (mouse.max(prev_end).min(cur.start), cur.start)
        };
        log::info!(
            "新建区间钳制：anchor={:.3} 落在 [{:.3}, {:.3}] 内部 → [{:.3}, {:.3}]",
            anchor,
            cur.start,
            cur.end,
            s,
            e
        );
        return (s, e);
    }

    // anchor 落在自由空隙 (lo, hi)。
    let mut lo = f64::NEG_INFINITY;
    let mut hi = f64::INFINITY;
    for iv in &sorted {
        if iv.end <= anchor {
            lo = lo.max(iv.end);
        }
        if iv.start >= anchor {
            hi = hi.min(iv.start);
        }
    }
    let (s, e) = if mouse >= anchor {
        (anchor, mouse.min(hi).max(anchor))
    } else {
        (mouse.max(lo).min(anchor), anchor)
    };
    log::info!(
        "新建区间钳制：anchor={:.3} 位于空隙 [{:.3}, {:.3}] → [{:.3}, {:.3}]",
        anchor,
        lo,
        hi,
        s,
        e
    );
    (s, e)
}

/// 区间 [s, e] 所在自由空隙的上下界（不含已占用区间）。
fn free_gap_bounds(intervals: &[Interval], s: f64, e: f64) -> (f64, f64) {
    let mut lo = f64::NEG_INFINITY;
    let mut hi = f64::INFINITY;
    for iv in intervals {
        if iv.end <= s {
            lo = lo.max(iv.end);
        } else if iv.start >= e {
            hi = hi.min(iv.start);
        } else {
            hi = hi.min(iv.start.max(lo));
        }
    }
    (lo, hi)
}

/// 把钳制后的区间撑到最小长度：优先撑长终点，其次压短起点；空隙不足时原样返回。
pub fn fit_min_len(intervals: &[Interval], s: f64, e: f64, min_len: f64) -> (f64, f64) {
    if e - s >= min_len {
        return (s, e);
    }
    let (lo, hi) = free_gap_bounds(intervals, s, e);
    let grown = s + min_len;
    if grown <= hi {
        return (s, grown);
    }
    let shrunk = e - min_len;
    if shrunk >= lo {
        return (shrunk, e);
    }
    (s, e)
}

/// 生成合法 YAML 标量（去掉文档起始标记与序列前缀）。
fn yaml_scalar(value: &str) -> String {
    if value.contains('\n') || value.contains('\r') {
        // 含换行：改用双引号转义，避免块标量缩进错乱。
        let escaped = value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r");
        return format!("\"{escaped}\"");
    }
    match serde_yaml::to_string(&vec![value.to_string()]) {
        Ok(text) => text
            .lines()
            .find_map(|line| line.strip_prefix("- "))
            .unwrap_or_default()
            .trim_end()
            .to_string(),
        Err(e) => {
            log::warn!("YAML 标量序列化失败（{e}），退回双引号包裹：{}", value);
            format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
        }
    }
}

/// 顶层按全角逗号切分，跳过方括号内部的逗号。
fn split_top_level(text: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut depth: i32 = 0;
    for ch in text.chars() {
        match ch {
            '[' => {
                depth += 1;
                cur.push(ch);
            }
            ']' => {
                depth = (depth - 1).max(0);
                cur.push(ch);
            }
            '，' if depth == 0 => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    parts.push(cur);
    parts
}

/// 解析旧格式区间列表文本：`[[1.000，2.000], [3.000，4.000]]`。
fn parse_legacy_intervals(text: &str) -> anyhow::Result<Vec<Interval>> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let inner = text
        .strip_prefix('[')
        .and_then(|t| t.strip_suffix(']'))
        .ok_or_else(|| anyhow::anyhow!("区间列表缺少最外层方括号：{text}"))?
        .trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }

    let mut items: Vec<String> = Vec::new();
    let mut rest = inner;
    loop {
        let trimmed = rest.trim_start();
        if trimmed.is_empty() {
            break;
        }
        let body = trimmed
            .strip_prefix('[')
            .ok_or_else(|| anyhow::anyhow!("区间项缺少左方括号：{trimmed}"))?;
        let end = body
            .find(']')
            .ok_or_else(|| anyhow::anyhow!("区间项缺少右方括号：{body}"))?;
        items.push(body[..end].trim().to_string());
        let after = body[end + 1..].trim_start();
        if let Some(next) = after.strip_prefix(',') {
            rest = next;
        } else if !after.is_empty() {
            return Err(anyhow::anyhow!("区间项之间缺少分隔符：{after}"));
        } else {
            break;
        }
    }

    let mut intervals = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let parts: Vec<&str> = item
            .split(['，', ','])
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() != 2 {
            return Err(anyhow::anyhow!(
                "第 {} 个区间必须恰好两个数字，实际 {} 个：{item}",
                i + 1,
                parts.len()
            ));
        }
        let mut start = parts[0]
            .parse::<f64>()
            .map_err(|e| anyhow::anyhow!("第 {} 个区间起点无法解析：{item}（{e}）", i + 1))?;
        let mut end = parts[1]
            .parse::<f64>()
            .map_err(|e| anyhow::anyhow!("第 {} 个区间终点无法解析：{item}（{e}）", i + 1))?;
        // 非有限数（NaN/inf）会让标注文件变成不可再读入的坏数据，必须挡掉。
        if !start.is_finite() || !end.is_finite() {
            return Err(anyhow::anyhow!(
                "第 {} 个区间含非法数值（{start}, {end}）：{item}",
                i + 1
            ));
        }
        if start > end {
            log::warn!(
                "旧格式第 {} 个区间起点 {:.3} 大于终点 {:.3}，已交换",
                i + 1,
                start,
                end
            );
            std::mem::swap(&mut start, &mut end);
        }
        intervals.push(Interval { start, end });
    }
    Ok(intervals)
}

/// 区间按起点排序，并裁掉重叠部分（保证同车道不重叠）。
fn normalize_intervals(intervals: &[Interval]) -> Vec<Interval> {
    let mut list = intervals.to_vec();
    list.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for i in 1..list.len() {
        if list[i - 1].end > list[i].start {
            log::warn!(
                "区间重叠：[{:.3}, {:.3}] 与 [{:.3}, {:.3}]，后者终点收敛到 {:.3}",
                list[i - 1].start,
                list[i - 1].end,
                list[i].start,
                list[i].end,
                list[i - 1].end
            );
            list[i].end = list[i - 1].end.max(list[i].start);
        }
    }
    list
}

/// 合并区间集合：按起点排序后合并重叠或首尾相接的部分。
fn merge_intervals(intervals: &[Interval]) -> Vec<Interval> {
    let mut list: Vec<Interval> = intervals.to_vec();
    list.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut merged: Vec<Interval> = Vec::with_capacity(list.len());
    for iv in list {
        match merged.last_mut() {
            // 与前一段相接或重叠：把终点撑到更远的那个。
            Some(last) if iv.start <= last.end => {
                if iv.end > last.end {
                    last.end = iv.end;
                }
            }
            _ => merged.push(iv),
        }
    }
    merged
}

/// 用基准集合从区间 `x` 中挖掉重叠部分，返回剩余片段（0~2 段）。
///
/// 端点相接不算重叠：`[0,10]` 与 `[10,20]` 互不影响。
fn subtract_intervals(x: Interval, base: &[Interval]) -> Vec<Interval> {
    let mut pieces = vec![x];
    for y in base {
        if pieces.is_empty() {
            break;
        }
        let mut next: Vec<Interval> = Vec::with_capacity(pieces.len() + 1);
        for p in pieces {
            if y.end <= p.start || y.start >= p.end {
                // 不相交：整段保留。
                next.push(p);
                continue;
            }
            // 相交：保留左侧片段。
            if p.start < y.start {
                next.push(Interval {
                    start: p.start,
                    end: y.start.min(p.end),
                });
            }
            // 相交：保留右侧片段。
            if p.end > y.end {
                next.push(Interval {
                    start: y.end.max(p.start),
                    end: p.end,
                });
            }
        }
        pieces = next;
    }
    pieces.retain(|p| p.end > p.start);
    pieces
}

impl Annotation {
    /// 高区分度配色，按车道序号循环取用。
    const PALETTE: [(u8, u8, u8); 8] = [
        (228, 26, 28),
        (55, 126, 184),
        (77, 175, 74),
        (152, 78, 163),
        (255, 127, 0),
        (166, 86, 40),
        (247, 129, 191),
        (0, 134, 142),
    ];

    /// 新建空文档。
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一条车道，返回其下标。
    pub fn add_lane(&mut self) -> usize {
        let index = self.lanes.len();
        let name = Self::default_lane_name(index);
        let color = Self::lane_color(index);
        self.lanes.push(Lane {
            name: name.clone(),
            color,
            intervals: Vec::new(),
        });
        log::info!("新增车道 #{}：{}", index, name);
        index
    }

    /// 删除指定车道（越界时忽略）。
    pub fn remove_lane(&mut self, lane: usize) {
        if lane < self.lanes.len() {
            let removed = self.lanes.remove(lane);
            log::info!("删除车道 #{}：{}", lane, removed.name);
        }
    }

    /// 移动车道：把 `from` 处的车道挪到 `to` 处，其余车道依次让位；返回新下标。
    ///
    /// 下标非法或起止相同时不做任何事。颜色跟着车道走，换位后不变。
    pub fn move_lane(&mut self, from: usize, to: usize) -> Option<usize> {
        if from >= self.lanes.len() || to >= self.lanes.len() {
            log::warn!("移动车道失败：下标越界（from={from}，to={to}）");
            return None;
        }
        if from == to {
            return None;
        }
        let lane = self.lanes.remove(from);
        self.lanes.insert(to, lane);
        log::info!(
            "车道 #{} 移动到 #{}（当前共 {} 条）",
            from,
            to,
            self.lanes.len()
        );
        Some(to)
    }

    /// 重命名车道；空名回退默认名，与其它车道重名时自动加后缀。
    pub fn rename_lane(&mut self, lane: usize, name: &str) {
        if lane >= self.lanes.len() {
            return;
        }
        let trimmed = name.trim();
        let base = if trimmed.is_empty() {
            Self::default_lane_name(lane)
        } else {
            trimmed.to_string()
        };
        let mut candidate = base.clone();
        let mut suffix = 2;
        while self
            .lanes
            .iter()
            .enumerate()
            .any(|(i, l)| i != lane && l.name == candidate)
        {
            candidate = format!("{}({})", base, suffix);
            suffix += 1;
        }
        self.lanes[lane].name = candidate.clone();
        log::info!("车道 #{} 改名为 {}", lane, candidate);
    }

    /// 默认车道名：`标注{index+1}`。
    pub fn default_lane_name(index: usize) -> String {
        format!("标注{}", index + 1)
    }

    /// 车道颜色：按序号循环取用固定配色。
    fn lane_color(index: usize) -> Color32 {
        let (r, g, b) = Self::PALETTE[index % Self::PALETTE.len()];
        Color32::from_rgb(r, g, b)
    }

    /// 新建区间；按 anchor/mouse 钳制到合法空隙，长度不足时撑到 min_len。
    pub fn add_interval(
        &mut self,
        lane: usize,
        anchor: f64,
        mouse: f64,
        min_len: f64,
    ) -> Option<usize> {
        let min_len = if min_len.is_finite() {
            min_len.max(0.0)
        } else {
            0.0
        };
        let Some(lane_ref) = self.lanes.get_mut(lane) else {
            log::warn!("新建区间失败：车道 #{} 不存在", lane);
            return None;
        };
        let (mut s, mut e) = clamp_new_range(&lane_ref.intervals, anchor, mouse);
        if e - s < min_len {
            let (lo, hi) = free_gap_bounds(&lane_ref.intervals, s, e);
            let (ns, ne) = fit_min_len(&lane_ref.intervals, s, e, min_len);
            if ne - ns >= min_len {
                log::info!(
                    "新建区间撑长：[{:.3}, {:.3}] → [{:.3}, {:.3}]（最小 {:.3}s，空隙 [{:.3}, {:.3}]）",
                    s,
                    e,
                    ns,
                    ne,
                    min_len,
                    lo,
                    hi
                );
                s = ns;
                e = ne;
            } else {
                log::warn!(
                    "新建区间失败：空隙 [{:.3}, {:.3}] 放不下 {:.3}s 最小长度，放弃创建",
                    lo,
                    hi,
                    min_len
                );
                return None;
            }
        }
        let pos = lane_ref.intervals.partition_point(|iv| iv.start < s);
        lane_ref
            .intervals
            .insert(pos, Interval { start: s, end: e });
        log::info!(
            "车道 #{} 新建区间 [{:.3}, {:.3}]（下标 {}）",
            lane,
            s,
            e,
            pos
        );
        Some(pos)
    }

    /// 删除指定区间（越界时忽略）。
    pub fn remove_interval(&mut self, lane: usize, index: usize) {
        if let Some(lane_ref) = self.lanes.get_mut(lane) {
            if index < lane_ref.intervals.len() {
                let iv = lane_ref.intervals.remove(index);
                log::info!("车道 #{} 删除区间 [{:.3}, {:.3}]", lane, iv.start, iv.end);
            }
        }
    }

    /// 查找包含给定时间的区间下标（零长度区间需时间完全相等）。
    pub fn interval_at(&self, lane: usize, time: f64) -> Option<usize> {
        let lane_ref = self.lanes.get(lane)?;
        lane_ref.intervals.iter().position(|iv| {
            if iv.start == iv.end {
                time == iv.start
            } else {
                time >= iv.start && time < iv.end
            }
        })
    }

    /// 调整区间起止；与邻居重叠时钳制，并保证长度不小于 min_len。
    pub fn resize_interval(
        &mut self,
        lane: usize,
        index: usize,
        new_start: f64,
        new_end: f64,
        min_len: f64,
    ) {
        let min_len = if min_len.is_finite() {
            min_len.max(0.0)
        } else {
            0.0
        };
        let Some(lane_ref) = self.lanes.get_mut(lane) else {
            log::warn!("调整区间失败：车道 #{} 不存在", lane);
            return;
        };
        if index >= lane_ref.intervals.len() {
            log::warn!("调整区间失败：车道 #{} 区间 #{} 不存在", lane, index);
            return;
        }

        let mut s = new_start;
        let mut e = new_end;
        if e < s {
            log::info!(
                "区间 #{} 终点 {:.3} 早于起点 {:.3}，终点收敛到起点",
                index,
                e,
                s
            );
            e = s;
        }
        let left_end = if index > 0 {
            Some(lane_ref.intervals[index - 1].end)
        } else {
            None
        };
        let right_start = if index + 1 < lane_ref.intervals.len() {
            Some(lane_ref.intervals[index + 1].start)
        } else {
            None
        };
        if let Some(le) = left_end {
            if s < le {
                log::info!(
                    "区间 #{} 起点 {:.3} 越过左邻终点 {:.3}，钳制到 {:.3}",
                    index,
                    s,
                    le,
                    le
                );
                s = le;
            }
        }
        if let Some(rs) = right_start {
            if e > rs {
                log::info!(
                    "区间 #{} 终点 {:.3} 越过右邻起点 {:.3}，钳制到 {:.3}",
                    index,
                    e,
                    rs,
                    rs
                );
                e = rs;
            }
        }
        if e - s < min_len {
            let grown = s + min_len;
            let can_grow = right_start.is_none_or(|rs| grown <= rs);
            if can_grow {
                log::info!(
                    "区间 #{} 长度 {:.3}s 小于最小 {:.3}s，终点撑到 {:.3}",
                    index,
                    e - s,
                    min_len,
                    grown
                );
                e = grown;
            } else {
                let shrunk = e - min_len;
                let can_shrink = left_end.is_none_or(|le| shrunk >= le);
                if can_shrink {
                    log::info!(
                        "区间 #{} 长度 {:.3}s 小于最小 {:.3}s，起点压到 {:.3}",
                        index,
                        e - s,
                        min_len,
                        shrunk
                    );
                    s = shrunk;
                } else {
                    log::warn!(
                        "区间 #{} 长度 {:.3}s 小于最小 {:.3}s：左右邻居空间不足，无法撑开",
                        index,
                        e - s,
                        min_len
                    );
                }
            }
        }
        if let Some(le) = left_end {
            if s < le {
                s = le;
            }
        }
        if let Some(rs) = right_start {
            if e > rs {
                e = rs;
            }
        }
        if e < s {
            e = s;
        }
        if e - s < min_len {
            // 左右邻居把区间挤死了：宁可保持原值，也不写入违规的零长度区间。
            log::warn!(
                "区间 #{} 长度 {:.3}s 小于最小 {:.3}s（受邻居限制），放弃本次调整并保持原值 [{:.3}, {:.3}]",
                index,
                e - s,
                min_len,
                lane_ref.intervals[index].start,
                lane_ref.intervals[index].end
            );
            return;
        }
        lane_ref.intervals[index] = Interval { start: s, end: e };
        log::info!("车道 #{} 区间 #{} 调整为 [{:.3}, {:.3}]", lane, index, s, e);
    }

    /// 把区间在 at 处拆成两段；at 必须严格位于区间内部且两段都满足最小长度。
    pub fn split_interval(&mut self, lane: usize, index: usize, at: f64, min_len: f64) -> bool {
        let min_len = if min_len.is_finite() {
            min_len.max(0.0)
        } else {
            0.0
        };
        let Some(lane_ref) = self.lanes.get_mut(lane) else {
            log::warn!("拆分区间失败：车道 #{} 不存在", lane);
            return false;
        };
        if index >= lane_ref.intervals.len() {
            log::warn!("拆分区间失败：车道 #{} 区间 #{} 不存在", lane, index);
            return false;
        }
        let iv = lane_ref.intervals[index];
        if at <= iv.start || at >= iv.end {
            log::warn!(
                "拆分区间失败：at={:.3} 不在 [{:.3}, {:.3}] 内部",
                at,
                iv.start,
                iv.end
            );
            return false;
        }
        if at - iv.start < min_len || iv.end - at < min_len {
            log::warn!(
                "拆分区间失败：at={:.3} 使两段长度 {:.3}s / {:.3}s 小于最小 {:.3}s",
                at,
                at - iv.start,
                iv.end - at,
                min_len
            );
            return false;
        }
        lane_ref.intervals[index] = Interval {
            start: iv.start,
            end: at,
        };
        lane_ref.intervals.insert(
            index + 1,
            Interval {
                start: at,
                end: iv.end,
            },
        );
        log::info!(
            "车道 #{} 区间 #{} 在 {:.3} 拆为 [{:.3}, {:.3}] 与 [{:.3}, {:.3}]",
            lane,
            index,
            at,
            iv.start,
            at,
            at,
            iv.end
        );
        true
    }

    /// 从第二行起逐行去掉与前面各行基准区间的重叠，返回统计。
    ///
    /// 基准集合随行累积：第二行以第一行为基准，第三行以第一+二行为基准，以此类推。
    /// 重叠部分按区间差集裁剪：基准在区间内部时切成两段，基准覆盖整个区间时删除。
    pub fn dedup_overlaps(&mut self, min_len: f64) -> DedupReport {
        let mut report = DedupReport::default();
        if self.lanes.len() < 2 {
            log::info!("去重叠跳过：车道不足 2 行");
            return report;
        }
        let min_len = if min_len.is_finite() {
            min_len.max(0.0)
        } else {
            0.0
        };

        // 基准集合：已处理各行区间的并集。
        let mut baseline = merge_intervals(&self.lanes[0].intervals);
        for lane_index in 1..self.lanes.len() {
            let original = std::mem::take(&mut self.lanes[lane_index].intervals);
            let mut kept: Vec<Interval> = Vec::with_capacity(original.len());
            for iv in original {
                let pieces = subtract_intervals(iv, &baseline);
                match pieces.len() {
                    0 => {
                        report.removed += 1;
                        log::info!(
                            "去重叠：车道 #{} 区间 [{:.3}, {:.3}] 被基准完全覆盖，已删除",
                            lane_index,
                            iv.start,
                            iv.end
                        );
                    }
                    1 => {
                        let p = pieces[0];
                        if p.start != iv.start || p.end != iv.end {
                            report.trimmed += 1;
                            log::info!(
                                "去重叠：车道 #{} 区间 [{:.3}, {:.3}] 裁短为 [{:.3}, {:.3}]",
                                lane_index,
                                iv.start,
                                iv.end,
                                p.start,
                                p.end
                            );
                        }
                    }
                    _ => {
                        report.split += 1;
                        log::info!(
                            "去重叠：车道 #{} 区间 [{:.3}, {:.3}] 被基准切开为 {} 段",
                            lane_index,
                            iv.start,
                            iv.end,
                            pieces.len()
                        );
                    }
                }
                for p in pieces {
                    if p.end - p.start < min_len {
                        report.dropped += 1;
                        log::warn!(
                            "去重叠：丢弃过短片段 [{:.3}, {:.3}]（长度 {:.3}s 小于最小 {:.3}s）",
                            p.start,
                            p.end,
                            p.end - p.start,
                            min_len
                        );
                        continue;
                    }
                    kept.push(p);
                }
            }
            self.lanes[lane_index].intervals = kept.clone();
            // 本行结果并入基准，供下一行使用。
            baseline = merge_intervals(
                &baseline
                    .iter()
                    .copied()
                    .chain(kept.iter().copied())
                    .collect::<Vec<_>>(),
            );
        }
        log::info!(
            "去重叠完成：删除 {} 个、切分 {} 个、裁短 {} 个、丢弃过短 {} 个",
            report.removed,
            report.split,
            report.trimmed,
            report.dropped
        );
        report
    }

    /// 清洗过短区间：空隙允许时撑到最小长度，否则丢弃；返回被处理的区间数。
    ///
    /// 旧版本写出的标注可能含 `[1135.683, 1135.683]` 这类零长度区间，
    /// 它们在界面上看不见也点不到，留着只会继续被写回文件。
    pub fn sanitize(&mut self, min_len: f64) -> usize {
        let mut touched = 0usize;
        for lane in &mut self.lanes {
            let original = std::mem::take(&mut lane.intervals);
            let mut kept: Vec<Interval> = Vec::with_capacity(original.len());
            for (i, iv) in original.iter().enumerate() {
                if (iv.end - iv.start) >= min_len {
                    kept.push(*iv);
                    continue;
                }
                // 撑长时把尚未处理的区间也算进空隙，避免与后面的区间重叠。
                let mut others: Vec<Interval> = kept.clone();
                others.extend(original.iter().skip(i + 1).copied());
                let (s, e) = fit_min_len(&others, iv.start, iv.end, min_len);
                if e - s >= min_len {
                    log::info!(
                        "清洗过短区间 [{:.3}, {:.3}] → [{:.3}, {:.3}]（最小 {:.3}s）",
                        iv.start,
                        iv.end,
                        s,
                        e,
                        min_len
                    );
                    kept.push(Interval { start: s, end: e });
                } else {
                    log::warn!(
                        "丢弃过短区间 [{:.3}, {:.3}]：长度 {:.3}s 小于最小 {:.3}s 且空隙不足",
                        iv.start,
                        iv.end,
                        iv.end - iv.start,
                        min_len
                    );
                }
                touched += 1;
            }
            lane.intervals = kept;
        }
        touched
    }

    /// 序列化为 YAML 文本。
    pub fn to_yaml(&self, video_name: &str) -> String {
        let mut out = String::new();
        out.push_str("video: ");
        out.push_str(&yaml_scalar(video_name));
        out.push('\n');
        if self.lanes.is_empty() {
            out.push_str("lanes: []\n");
            return out;
        }
        out.push_str("lanes:\n");
        for lane in &self.lanes {
            out.push_str("  - name: ");
            out.push_str(&yaml_scalar(&lane.name));
            out.push('\n');
            // 颜色随车道一起保存：换位或重新打开文件后颜色都不变。
            out.push_str(&format!("    color: \"{}\"\n", color_to_hex(lane.color)));
            if lane.intervals.is_empty() {
                out.push_str("    intervals: []\n");
                continue;
            }
            out.push_str("    intervals:\n");
            for iv in &lane.intervals {
                out.push_str(&format!("      - [{:.3}, {:.3}]\n", iv.start, iv.end));
            }
        }
        out
    }

    /// 解析 YAML 文本；失败返回 Err。
    pub fn from_yaml(text: &str) -> anyhow::Result<Annotation> {
        let doc: YamlDoc =
            serde_yaml::from_str(text).map_err(|e| anyhow::anyhow!("YAML 解析失败：{e}"))?;
        log::info!(
            "解析 YAML 标注：视频「{}」，车道 {} 条",
            doc.video,
            doc.lanes.len()
        );
        let mut lanes: Vec<(Option<String>, Option<Color32>, Vec<Interval>)> =
            Vec::with_capacity(doc.lanes.len());
        for lane in doc.lanes {
            let mut intervals = Vec::with_capacity(lane.intervals.len());
            for (i, pair) in lane.intervals.into_iter().enumerate() {
                if pair.len() != 2 {
                    return Err(anyhow::anyhow!(
                        "区间 #{} 必须恰好两个数字，实际 {} 个",
                        i + 1,
                        pair.len()
                    ));
                }
                let (mut s, mut e) = (pair[0], pair[1]);
                if !s.is_finite() || !e.is_finite() {
                    return Err(anyhow::anyhow!("区间 #{} 含非法数值：{}, {}", i + 1, s, e));
                }
                if s > e {
                    log::warn!("区间 #{} 起点 {:.3} 大于终点 {:.3}，已交换", i + 1, s, e);
                    std::mem::swap(&mut s, &mut e);
                }
                if s == e {
                    log::warn!("区间 #{} 为零长度（{:.3}），已保留", i + 1, s);
                }
                intervals.push(Interval { start: s, end: e });
            }
            // 颜色缺失或非法时退回按行号推导。
            let color = match lane.color.as_deref() {
                Some(text) => match color_from_hex(text) {
                    Some(c) => Some(c),
                    None => {
                        log::warn!("车道颜色「{text}」格式非法，改用按行号推导的颜色");
                        None
                    }
                },
                None => None,
            };
            lanes.push((lane.name, color, intervals));
        }
        Ok(Annotation::from_lanes(lanes))
    }

    /// 解析旧版文本格式（用户已有 .txt 文件），失败返回 Err。
    pub fn from_legacy_text(text: &str) -> anyhow::Result<Annotation> {
        let text = text.trim();
        if text.is_empty() {
            return Err(anyhow::anyhow!("旧格式内容为空"));
        }
        let segments = split_top_level(text);
        let mut lanes: Vec<(Option<String>, Option<Color32>, Vec<Interval>)> = Vec::new();
        for (i, segment) in segments.iter().enumerate().skip(1) {
            let segment = segment.trim();
            if segment.is_empty() {
                continue;
            }
            let (name, list) = segment.split_once('：').ok_or_else(|| {
                anyhow::anyhow!("旧格式第 {} 段缺少全角冒号「：」：{segment}", i + 1)
            })?;
            let name = name.trim();
            let intervals = parse_legacy_intervals(list)
                .map_err(|e| anyhow::anyhow!("旧格式第 {} 段（{}）解析失败：{e}", i + 1, name))?;
            lanes.push((
                if name.is_empty() {
                    None
                } else {
                    Some(name.to_string())
                },
                // 旧格式没有颜色信息，按行号推导。
                None,
                intervals,
            ));
        }
        log::info!(
            "解析旧格式标注：视频「{}」，车道 {} 条",
            segments[0].trim(),
            lanes.len()
        );
        Ok(Annotation::from_lanes(lanes))
    }

    /// 由「车道名 + 颜色 + 区间」构造文档：补默认名、去重、整理区间顺序。
    ///
    /// 颜色缺省时按行号推导（旧格式文件没有颜色信息）。
    fn from_lanes(lanes: Vec<(Option<String>, Option<Color32>, Vec<Interval>)>) -> Annotation {
        let mut ann = Annotation::new();
        for (_, color, intervals) in &lanes {
            let index = ann.lanes.len();
            ann.lanes.push(Lane {
                name: String::new(),
                color: color.unwrap_or_else(|| Self::lane_color(index)),
                intervals: normalize_intervals(intervals),
            });
        }
        for (index, (name, _, _)) in lanes.into_iter().enumerate() {
            ann.rename_lane(index, name.as_deref().unwrap_or(""));
        }
        ann
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXPECTED_YAML: &str = "video: 视频名\nlanes:\n  - name: 标注1\n    color: \"#e41a1c\"\n    intervals:\n      - [12.345, 20.100]\n      - [30.000, 45.500]\n  - name: 标注2\n    color: \"#377eb8\"\n    intervals: []\n";

    const LEGACY_TEXT: &str = "视频名，标注1：[[12.345，20.100], [30.000，45.500]]，标注2：[]";

    fn sample() -> Annotation {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_lane();
        ann.lanes[0].intervals = vec![
            Interval {
                start: 12.345,
                end: 20.100,
            },
            Interval {
                start: 30.0,
                end: 45.5,
            },
        ];
        ann
    }

    fn assert_iv(iv: Interval, start: f64, end: f64) {
        assert!(
            (iv.start - start).abs() < 1e-9 && (iv.end - end).abs() < 1e-9,
            "期望 [{start}, {end}]，实际 [{:.3}, {:.3}]",
            iv.start,
            iv.end
        );
    }

    fn assert_sorted_no_overlap(intervals: &[Interval]) {
        for w in intervals.windows(2) {
            assert!(w[0].end <= w[1].start, "区间重叠: {:?} 与 {:?}", w[0], w[1]);
        }
    }

    #[test]
    fn min_interval_len_scales_with_duration() {
        assert!((min_interval_len(60.0) - 0.06).abs() < 1e-12);
        assert_eq!(min_interval_len(3600.0), 1.0);
        assert_eq!(min_interval_len(0.0), 1.0);
        assert_eq!(min_interval_len(-5.0), 1.0);
        assert_eq!(min_interval_len(f64::NAN), 1.0);
    }

    #[test]
    fn clamp_new_range_user_example() {
        let ivs = vec![Interval {
            start: 10.0,
            end: 20.0,
        }];
        let (s, e) = clamp_new_range(&ivs, 5.0, 15.0);
        assert_iv(Interval { start: s, end: e }, 5.0, 10.0);
    }

    #[test]
    fn clamp_new_range_variants() {
        let ivs = vec![Interval {
            start: 10.0,
            end: 20.0,
        }];
        let (s, e) = clamp_new_range(&ivs, 5.0, 25.0);
        assert_iv(Interval { start: s, end: e }, 5.0, 10.0);

        let (s, e) = clamp_new_range(&ivs, 15.0, 25.0);
        assert_iv(Interval { start: s, end: e }, 20.0, 25.0);

        let (s, e) = clamp_new_range(&ivs, 25.0, 5.0);
        assert_iv(Interval { start: s, end: e }, 20.0, 25.0);

        let (s, e) = clamp_new_range(&[], 5.0, 15.0);
        assert_iv(Interval { start: s, end: e }, 5.0, 15.0);
    }

    #[test]
    fn add_interval_uses_clamped_range() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.lanes[0].intervals = vec![Interval {
            start: 10.0,
            end: 20.0,
        }];
        let idx = ann.add_interval(0, 5.0, 15.0, 0.1).expect("应当创建区间");
        assert_iv(ann.lanes[0].intervals[idx], 5.0, 10.0);
        assert_sorted_no_overlap(&ann.lanes[0].intervals);
    }

    #[test]
    fn add_interval_returns_none_when_gap_too_small() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.lanes[0].intervals = vec![
            Interval {
                start: 10.0,
                end: 20.0,
            },
            Interval {
                start: 30.0,
                end: 40.0,
            },
        ];
        assert!(ann.add_interval(0, 25.0, 25.0, 15.0).is_none());
        assert_eq!(ann.lanes[0].intervals.len(), 2);
        assert_sorted_no_overlap(&ann.lanes[0].intervals);
    }

    #[test]
    fn add_interval_on_invalid_lane() {
        let mut ann = Annotation::new();
        assert!(ann.add_interval(3, 0.0, 1.0, 0.1).is_none());
    }

    #[test]
    fn add_interval_backward_creates_range() {
        let mut ann = Annotation::new();
        ann.add_lane();
        let idx = ann.add_interval(0, 10.0, 5.0, 0.1).expect("应当创建区间");
        assert_iv(ann.lanes[0].intervals[idx], 5.0, 10.0);
    }

    #[test]
    fn add_interval_keeps_no_overlap() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_interval(0, 0.0, 10.0, 0.1);
        ann.add_interval(0, 5.0, 15.0, 0.1);
        ann.add_interval(0, 2.0, 3.0, 0.1);
        assert_sorted_no_overlap(&ann.lanes[0].intervals);
    }

    #[test]
    fn intervals_sorted_by_start() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_interval(0, 30.0, 40.0, 0.1);
        ann.add_interval(0, 10.0, 20.0, 0.1);
        ann.add_interval(0, 20.0, 25.0, 0.1);
        let starts: Vec<f64> = ann.lanes[0].intervals.iter().map(|iv| iv.start).collect();
        let mut sorted = starts.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(starts, sorted);
    }

    #[test]
    fn resize_interval_enforces_min_len() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_interval(0, 0.0, 5.0, 0.1);
        ann.resize_interval(0, 0, 2.0, 2.0, 0.5);
        let iv = ann.lanes[0].intervals[0];
        assert!(
            (iv.end - iv.start - 0.5).abs() < 1e-9,
            "长度应为 0.5s，实际 {:.3}s",
            iv.end - iv.start
        );
        assert_sorted_no_overlap(&ann.lanes[0].intervals);
    }

    #[test]
    fn resize_interval_clamped_by_neighbors() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_interval(0, 0.0, 5.0, 0.1);
        ann.add_interval(0, 10.0, 20.0, 0.1);
        ann.resize_interval(0, 1, 2.0, 15.0, 0.1);
        ann.resize_interval(0, 0, 0.0, 15.0, 0.1);
        let ivs = &ann.lanes[0].intervals;
        assert_eq!(ivs[1].start, 5.0);
        assert_eq!(ivs[0].end, 5.0);
        assert_sorted_no_overlap(ivs);
    }

    #[test]
    fn resize_interval_keeps_start_le_end() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_interval(0, 0.0, 5.0, 0.1);
        ann.resize_interval(0, 0, 9.0, 3.0, 1.0);
        let iv = ann.lanes[0].intervals[0];
        assert!(iv.start <= iv.end);
        assert_eq!(iv.start, 9.0);
        assert!(
            (iv.end - iv.start - 1.0).abs() < 1e-9,
            "长度应为 1.0s，实际 {:.3}s",
            iv.end - iv.start
        );
    }

    #[test]
    fn split_interval_splits_in_middle() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_interval(0, 0.0, 10.0, 0.1);
        assert!(ann.split_interval(0, 0, 5.0, 1.0));
        let ivs = &ann.lanes[0].intervals;
        assert_eq!(ivs.len(), 2);
        assert_iv(ivs[0], 0.0, 5.0);
        assert_iv(ivs[1], 5.0, 10.0);
    }

    #[test]
    fn split_interval_rejects_out_of_range() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_interval(0, 0.0, 10.0, 0.1);
        assert!(!ann.split_interval(0, 0, 0.0, 1.0));
        assert!(!ann.split_interval(0, 0, 10.0, 1.0));
        assert!(!ann.split_interval(0, 0, 20.0, 1.0));
        assert_eq!(ann.lanes[0].intervals.len(), 1);
    }

    #[test]
    fn split_interval_rejects_too_close_to_edge() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_interval(0, 0.0, 10.0, 0.1);
        assert!(!ann.split_interval(0, 0, 0.5, 1.0));
        assert_eq!(ann.lanes[0].intervals.len(), 1);
        assert_iv(ann.lanes[0].intervals[0], 0.0, 10.0);
    }

    #[test]
    fn rename_lane_fallback_and_dedup() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_lane();
        ann.add_lane();

        ann.rename_lane(2, "   ");
        assert_eq!(ann.lanes[2].name, "标注3");

        ann.rename_lane(1, "标注1");
        assert_eq!(ann.lanes[1].name, "标注1(2)");

        ann.rename_lane(2, "标注1");
        assert_eq!(ann.lanes[2].name, "标注1(3)");
    }

    #[test]
    fn to_yaml_matches_expected_format() {
        assert_eq!(sample().to_yaml("视频名"), EXPECTED_YAML);
    }

    #[test]
    fn fit_min_len_grows_end_then_start() {
        let ivs = vec![Interval {
            start: 10.0,
            end: 20.0,
        }];
        // 长度已够时原样返回。
        assert_eq!(fit_min_len(&ivs, 1.0, 2.0, 1.0), (1.0, 2.0));
        // 空隙足够时优先撑长终点。
        assert_eq!(fit_min_len(&ivs, 1.0, 1.2, 1.0), (1.0, 2.0));
        // 撑长会越过右邻时改为压短起点。
        assert_eq!(fit_min_len(&ivs, 9.5, 10.0, 1.0), (9.0, 10.0));
        // 左右都被占满、空隙放不下时原样返回，交由调用方放弃创建。
        let tight = vec![
            Interval {
                start: 0.0,
                end: 9.5,
            },
            Interval {
                start: 10.0,
                end: 20.0,
            },
        ];
        assert_eq!(fit_min_len(&tight, 9.5, 10.0, 5.0), (9.5, 10.0));
    }

    #[test]
    fn legacy_text_rejects_non_finite_numbers() {
        // NaN/inf 进内存后会写成不可再读入的 YAML，必须在解析阶段挡掉。
        let bad = "视频名，标注1：[[NaN，1.000]]";
        assert!(Annotation::from_legacy_text(bad).is_err());
        let bad2 = "视频名，标注1：[[0.000，inf]]";
        assert!(Annotation::from_legacy_text(bad2).is_err());
    }

    #[test]
    fn legacy_text_swaps_reversed_interval() {
        let ann = Annotation::from_legacy_text("视频名，标注1：[[20.000，10.000]]")
            .expect("应当解析成功");
        assert_iv(ann.lanes[0].intervals[0], 10.0, 20.0);
    }

    #[test]
    fn resize_keeps_original_when_neighbors_squeeze_it() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.lanes[0].intervals = vec![
            Interval {
                start: 0.0,
                end: 10.0,
            },
            Interval {
                start: 10.2,
                end: 20.0,
            },
        ];
        // 中间插一个被邻居挤死的区间，再尝试把它拖短。
        ann.lanes[0].intervals.insert(
            1,
            Interval {
                start: 10.0,
                end: 10.2,
            },
        );
        let before = ann.lanes[0].intervals[1];
        ann.resize_interval(0, 1, 10.2, 10.2, 1.0);
        let after = ann.lanes[0].intervals[1];
        assert_eq!(
            (after.start, after.end),
            (before.start, before.end),
            "邻居挤紧时不应写入违规区间，应保持原值"
        );
        assert!(
            (after.end - after.start).abs() > 0.0,
            "区间长度被写成了 0：{after:?}"
        );
    }

    #[test]
    fn sanitize_fixes_or_drops_short_intervals() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.lanes[0].intervals = vec![
            Interval {
                start: 1135.683,
                end: 1135.683,
            },
            Interval {
                start: 20.0,
                end: 30.0,
            },
        ];
        let fixed = ann.sanitize(1.0);
        assert_eq!(fixed, 1, "应处理 1 个过短区间");
        let ivs = &ann.lanes[0].intervals;
        assert_eq!(ivs.len(), 2, "过短区间应被撑开而不是丢弃");
        assert!(ivs[0].end - ivs[0].start >= 1.0 - 1e-9);
        assert!(!ann.to_yaml("v").contains("1135.683, 1135.683"));
    }

    #[test]
    fn sanitize_drops_short_interval_without_room() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.lanes[0].intervals = vec![
            Interval {
                start: 0.0,
                end: 10.0,
            },
            Interval {
                start: 10.0,
                end: 10.0,
            },
            Interval {
                start: 10.0,
                end: 20.0,
            },
        ];
        let fixed = ann.sanitize(1.0);
        assert_eq!(fixed, 1);
        assert_eq!(ann.lanes[0].intervals.len(), 2, "撑不开的过短区间应被丢弃");
    }

    #[test]
    fn to_yaml_without_lanes() {
        let ann = Annotation::new();
        assert_eq!(ann.to_yaml("视频名"), "video: 视频名\nlanes: []\n");
    }

    #[test]
    fn from_yaml_roundtrip() {
        let ann = Annotation::from_yaml(EXPECTED_YAML).expect("应当解析成功");
        assert_eq!(ann.lanes.len(), 2);
        assert_eq!(ann.lanes[0].name, "标注1");
        assert_eq!(ann.lanes[1].name, "标注2");
        assert_eq!(ann.lanes[0].intervals.len(), 2);
        assert_iv(ann.lanes[0].intervals[0], 12.345, 20.100);
        assert_iv(ann.lanes[0].intervals[1], 30.000, 45.500);
        assert!(ann.lanes[1].intervals.is_empty());
        assert_eq!(ann.to_yaml("视频名"), EXPECTED_YAML);
    }

    #[test]
    fn from_yaml_roundtrip_special_lane_name() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.rename_lane(0, "a: b #c 中文");
        let text = ann.to_yaml("视频名");
        let parsed = Annotation::from_yaml(&text).expect("应当解析成功");
        assert_eq!(parsed.lanes[0].name, "a: b #c 中文");
        assert_eq!(parsed.to_yaml("视频名"), text);
    }

    #[test]
    fn from_yaml_rejects_bad_input() {
        assert!(Annotation::from_yaml("这不是 YAML").is_err());
        assert!(Annotation::from_yaml("lanes: 5").is_err());
        assert!(Annotation::from_yaml("lanes:\n  - intervals:\n      - [1.0]").is_err());
        assert!(Annotation::from_yaml("lanes:\n  - intervals:\n      - [1.0, 2.0, 3.0]").is_err());
    }

    #[test]
    fn from_yaml_dedups_lane_names() {
        let text = "video: 视频名\nlanes:\n  - name: 标注1\n    intervals: []\n  - name: 标注1\n    intervals: []\n  - intervals: []\n";
        let ann = Annotation::from_yaml(text).expect("应当解析成功");
        assert_eq!(ann.lanes[0].name, "标注1");
        assert_eq!(ann.lanes[1].name, "标注1(2)");
        assert_eq!(ann.lanes[2].name, "标注3");
    }

    #[test]
    fn from_legacy_text_parses_old_format() {
        let ann = Annotation::from_legacy_text(LEGACY_TEXT).expect("应当解析成功");
        assert_eq!(ann.lanes.len(), 2);
        assert_eq!(ann.lanes[0].name, "标注1");
        assert_eq!(ann.lanes[1].name, "标注2");
        assert_eq!(ann.lanes[0].intervals.len(), 2);
        assert_iv(ann.lanes[0].intervals[0], 12.345, 20.100);
        assert_iv(ann.lanes[0].intervals[1], 30.000, 45.500);
        assert!(ann.lanes[1].intervals.is_empty());
    }

    #[test]
    fn from_legacy_text_rejects_bad_input() {
        assert!(Annotation::from_legacy_text("").is_err());
        assert!(Annotation::from_legacy_text("视频名，标注1：[[1.0]]").is_err());
        assert!(Annotation::from_legacy_text("视频名，标注1：[[a，b]]").is_err());
        assert!(Annotation::from_legacy_text("视频名，标注1").is_err());
    }

    #[test]
    fn lane_colors_differ() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_lane();
        assert_ne!(ann.lanes[0].color, ann.lanes[1].color);
    }

    #[test]
    fn lane_colors_reloaded_from_file() {
        let ann = Annotation::from_yaml(EXPECTED_YAML).expect("应当解析成功");
        let mut fresh = Annotation::new();
        fresh.add_lane();
        fresh.add_lane();
        assert_eq!(ann.lanes[0].color, fresh.lanes[0].color);
        assert_eq!(ann.lanes[1].color, fresh.lanes[1].color);
    }

    #[test]
    fn lane_color_survives_reorder_and_reload() {
        // 换位后颜色必须跟着车道走。
        let mut ann = Annotation::new();
        for _ in 0..3 {
            ann.add_lane();
        }
        ann.lanes[0].name = "A".to_string();
        ann.lanes[1].name = "B".to_string();
        ann.lanes[2].name = "C".to_string();
        let color_a = ann.lanes[0].color;
        let color_b = ann.lanes[1].color;

        ann.move_lane(0, 2);
        assert_eq!(ann.lanes[2].color, color_a, "换位后颜色变了");
        assert_eq!(ann.lanes[0].color, color_b, "换位后其它车道颜色变了");

        // 存盘再读回来，颜色依旧不变。
        let text = ann.to_yaml("视频名");
        let reloaded = Annotation::from_yaml(&text).expect("应当解析成功");
        assert_eq!(reloaded.lanes[2].color, color_a, "重新打开后颜色变了");
        assert_eq!(
            reloaded.lanes[0].color, color_b,
            "重新打开后其它车道颜色变了"
        );
    }

    #[test]
    fn lane_color_falls_back_to_index_when_missing() {
        // 旧文件没有 color 字段：按行号推导颜色。
        let text = "video: 视频名\nlanes:\n  - name: 标注1\n    intervals: []\n  - name: 标注2\n    intervals: []\n";
        let ann = Annotation::from_yaml(text).expect("应当解析成功");
        let mut fresh = Annotation::new();
        fresh.add_lane();
        fresh.add_lane();
        assert_eq!(ann.lanes[0].color, fresh.lanes[0].color);
        assert_eq!(ann.lanes[1].color, fresh.lanes[1].color);
    }

    #[test]
    fn lane_color_invalid_falls_back_to_index() {
        let text = "video: 视频名\nlanes:\n  - name: 标注1\n    color: \"not-a-color\"\n    intervals: []\n";
        let ann = Annotation::from_yaml(text).expect("应当解析成功");
        let mut fresh = Annotation::new();
        fresh.add_lane();
        assert_eq!(ann.lanes[0].color, fresh.lanes[0].color);
    }

    /// 构造指定车道的区间列表，便于测试去重叠。
    fn lanes_with(rows: &[&[(f64, f64)]]) -> Annotation {
        let mut ann = Annotation::new();
        for row in rows {
            ann.add_lane();
            ann.lanes.last_mut().expect("车道已创建").intervals = row
                .iter()
                .map(|(s, e)| Interval { start: *s, end: *e })
                .collect();
        }
        ann
    }

    #[test]
    fn dedup_trims_partial_overlap() {
        // 基准 10~20，区间 15~30 → 裁掉前半段 15~20。
        let mut ann = lanes_with(&[&[(10.0, 20.0)], &[(15.0, 30.0)]]);
        let report = ann.dedup_overlaps(0.0);
        assert_eq!(report.trimmed, 1);
        assert_eq!(ann.lanes[1].intervals.len(), 1);
        assert_iv(ann.lanes[1].intervals[0], 20.0, 30.0);

        // 基准 10~20，区间 5~15 → 裁掉后半段 10~15。
        let mut ann = lanes_with(&[&[(10.0, 20.0)], &[(5.0, 15.0)]]);
        ann.dedup_overlaps(0.0);
        assert_eq!(ann.lanes[1].intervals.len(), 1);
        assert_iv(ann.lanes[1].intervals[0], 5.0, 10.0);
    }

    #[test]
    fn dedup_removes_interval_inside_baseline() {
        let mut ann = lanes_with(&[&[(10.0, 20.0)], &[(15.0, 18.0)]]);
        let report = ann.dedup_overlaps(0.0);
        assert_eq!(report.removed, 1);
        assert!(ann.lanes[1].intervals.is_empty());
    }

    #[test]
    fn dedup_splits_interval_around_baseline() {
        let mut ann = lanes_with(&[&[(15.0, 18.0)], &[(10.0, 20.0)]]);
        let report = ann.dedup_overlaps(0.0);
        assert_eq!(report.split, 1);
        assert_eq!(ann.lanes[1].intervals.len(), 2);
        assert_iv(ann.lanes[1].intervals[0], 10.0, 15.0);
        assert_iv(ann.lanes[1].intervals[1], 18.0, 20.0);
    }

    #[test]
    fn dedup_baseline_accumulates_down_lanes() {
        // 第二行 0~10 被第一行 5~15 裁成 0~5；第三行 4~6 与第二行重叠应被删除。
        let mut ann = lanes_with(&[&[(5.0, 15.0)], &[(0.0, 10.0)], &[(4.0, 6.0)]]);
        let report = ann.dedup_overlaps(0.0);
        assert_eq!(ann.lanes[1].intervals.len(), 1);
        assert_iv(ann.lanes[1].intervals[0], 0.0, 5.0);
        assert!(ann.lanes[2].intervals.is_empty());
        assert_eq!(report.removed, 1);
    }

    #[test]
    fn dedup_keeps_touching_intervals() {
        let mut ann = lanes_with(&[&[(0.0, 10.0)], &[(10.0, 20.0)]]);
        let report = ann.dedup_overlaps(0.0);
        assert!(report.is_noop());
        assert_eq!(ann.lanes[1].intervals.len(), 1);
        assert_iv(ann.lanes[1].intervals[0], 10.0, 20.0);
    }

    #[test]
    fn dedup_drops_pieces_shorter_than_min_len() {
        // 基准 10~20，区间 9.5~30 → 左侧碎片 9.5~10 短于最小长度被丢弃。
        let mut ann = lanes_with(&[&[(10.0, 20.0)], &[(9.5, 30.0)]]);
        let report = ann.dedup_overlaps(1.0);
        assert_eq!(report.dropped, 1);
        assert_eq!(ann.lanes[1].intervals.len(), 1);
        assert_iv(ann.lanes[1].intervals[0], 20.0, 30.0);
    }

    #[test]
    fn dedup_skips_single_lane() {
        let mut ann = lanes_with(&[&[(0.0, 10.0)]]);
        let report = ann.dedup_overlaps(0.0);
        assert!(report.is_noop());
        assert_eq!(ann.lanes[0].intervals.len(), 1);
    }

    #[test]
    fn move_lane_swaps_rows() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_lane();
        ann.add_lane();
        ann.lanes[0].name = "A".to_string();
        ann.lanes[1].name = "B".to_string();
        ann.lanes[2].name = "C".to_string();

        // 第一行拖到第三行：中间两行依次上移。
        assert_eq!(ann.move_lane(0, 2), Some(2));
        assert_eq!(ann.lanes[0].name, "B");
        assert_eq!(ann.lanes[1].name, "C");
        assert_eq!(ann.lanes[2].name, "A");

        // 第三行拖回第一行。
        assert_eq!(ann.move_lane(2, 0), Some(0));
        assert_eq!(ann.lanes[0].name, "A");
        assert_eq!(ann.lanes[1].name, "B");
        assert_eq!(ann.lanes[2].name, "C");
    }

    #[test]
    fn move_lane_rejects_invalid_index() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_lane();
        assert_eq!(ann.move_lane(0, 0), None, "起止相同不应移动");
        assert_eq!(ann.move_lane(0, 5), None, "目标越界");
        assert_eq!(ann.move_lane(5, 0), None, "来源越界");
        assert_eq!(ann.lanes.len(), 2);
    }
}
