//! 标注数据模型：车道、时间区间，以及文本序列化输出。

use egui::Color32;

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

    /// 新建区间；与邻居重叠时收缩本区间（可为零长度），返回下标。
    pub fn add_interval(&mut self, lane: usize, start: f64, end: f64) -> Option<usize> {
        let lane_ref = self.lanes.get_mut(lane)?;
        let end = if end < start { start } else { end };
        let pos = lane_ref.intervals.partition_point(|iv| iv.start < start);
        lane_ref.intervals.insert(pos, Interval { start, end });

        let mut s = start;
        let mut e = end;
        if pos > 0 {
            let left = lane_ref.intervals[pos - 1];
            if left.end > s {
                s = left.end;
            }
        }
        if pos + 1 < lane_ref.intervals.len() {
            let right = lane_ref.intervals[pos + 1];
            if right.start < e {
                e = right.start;
            }
        }
        if e < s {
            e = s;
        }
        lane_ref.intervals[pos] = Interval { start: s, end: e };
        log::info!("车道 #{} 新建区间 [{:.3}, {:.3}]", lane, s, e);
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

    /// 调整区间起止；越界或与邻居重叠时钳制，保证不重叠且 start <= end。
    pub fn resize_interval(&mut self, lane: usize, index: usize, new_start: f64, new_end: f64) {
        let Some(lane_ref) = self.lanes.get_mut(lane) else {
            return;
        };
        if index >= lane_ref.intervals.len() {
            return;
        }
        let mut s = new_start;
        let mut e = if new_end < new_start {
            new_start
        } else {
            new_end
        };
        if index > 0 {
            let left = lane_ref.intervals[index - 1];
            if s < left.end {
                s = left.end;
            }
        }
        if index + 1 < lane_ref.intervals.len() {
            let right = lane_ref.intervals[index + 1];
            if s > right.start {
                s = right.start;
            }
            if e > right.start {
                e = right.start;
            }
        }
        if e < s {
            e = s;
        }
        lane_ref.intervals[index] = Interval { start: s, end: e };
        log::info!("车道 #{} 区间 #{} 调整为 [{:.3}, {:.3}]", lane, index, s, e);
    }

    /// 序列化为文本：`视频名，标注1：[[0.000，1.000]]，标注2：[]`。
    pub fn to_text(&self, video_name: &str) -> String {
        let mut out = String::from(video_name);
        for lane in &self.lanes {
            out.push('，');
            out.push_str(&lane.name);
            out.push('：');
            let items: Vec<String> = lane
                .intervals
                .iter()
                .map(|iv| format!("[{:.3}，{:.3}]", iv.start, iv.end))
                .collect();
            out.push('[');
            out.push_str(&items.join(", "));
            out.push(']');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        ann.lanes[1].intervals = vec![Interval {
            start: 0.0,
            end: 5.0,
        }];
        ann
    }

    #[test]
    fn add_interval_with_reversed_end() {
        let mut ann = Annotation::new();
        ann.add_lane();
        let idx = ann.add_interval(0, 10.0, 5.0).unwrap();
        let iv = ann.lanes[0].intervals[idx];
        assert_eq!(iv.end, iv.start);
        assert_eq!(iv.end, 10.0);
    }

    #[test]
    fn add_interval_on_invalid_lane() {
        let mut ann = Annotation::new();
        assert!(ann.add_interval(3, 0.0, 1.0).is_none());
    }

    #[test]
    fn add_interval_keeps_no_overlap() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_interval(0, 0.0, 10.0);
        ann.add_interval(0, 5.0, 15.0);
        ann.add_interval(0, 2.0, 3.0);
        let ivs = &ann.lanes[0].intervals;
        for w in ivs.windows(2) {
            assert!(w[0].end <= w[1].start, "区间重叠: {:?} 与 {:?}", w[0], w[1]);
        }
    }

    #[test]
    fn intervals_sorted_by_start() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_interval(0, 30.0, 40.0);
        ann.add_interval(0, 10.0, 20.0);
        ann.add_interval(0, 20.0, 25.0);
        let starts: Vec<f64> = ann.lanes[0].intervals.iter().map(|iv| iv.start).collect();
        let mut sorted = starts.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(starts, sorted);
    }

    #[test]
    fn resize_interval_clamped_by_neighbors() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_interval(0, 0.0, 5.0);
        ann.add_interval(0, 10.0, 20.0);
        ann.resize_interval(0, 1, 2.0, 15.0);
        ann.resize_interval(0, 0, 0.0, 15.0);
        let ivs = &ann.lanes[0].intervals;
        assert_eq!(ivs[1].start, 5.0);
        assert_eq!(ivs[0].end, 5.0);
        for w in ivs.windows(2) {
            assert!(w[0].end <= w[1].start);
        }
    }

    #[test]
    fn resize_interval_keeps_start_le_end() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_interval(0, 0.0, 5.0);
        ann.resize_interval(0, 0, 9.0, 3.0);
        let iv = ann.lanes[0].intervals[0];
        assert!(iv.start <= iv.end);
        assert_eq!(iv.start, 9.0);
        assert_eq!(iv.end, 9.0);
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
    fn to_text_matches_expected_format() {
        let ann = sample();
        assert_eq!(
            ann.to_text("视频名"),
            "视频名，标注1：[[12.345，20.100], [30.000，45.500]]，标注2：[[0.000，5.000]]"
        );
    }

    #[test]
    fn to_text_empty_lane() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.rename_lane(0, "标注2");
        assert_eq!(ann.to_text("视频名"), "视频名，标注2：[]");
    }

    #[test]
    fn lane_colors_differ() {
        let mut ann = Annotation::new();
        ann.add_lane();
        ann.add_lane();
        assert_ne!(ann.lanes[0].color, ann.lanes[1].color);
    }
}
