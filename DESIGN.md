# Video Annotator — 设计文档

跨平台（Windows x64 / Linux x64）Rust GUI 视频标注工具。纯 Rust GUI（egui/eframe）+ 外部 ffmpeg 解码，画面无音频。

## 0. 决策记录

| 项 | 决策 |
|---|---|
| GUI 框架 | eframe + egui（纯 Rust，无系统 GUI 依赖，跨平台一致） |
| 解码 | 附带最新版 ffmpeg/ffprobe，spawn 子进程 + rawvideo 管道 |
| 音频 | 不支持（仅画面） |
| 帧率归一 | ffmpeg `fps=30` 滤镜，帧序号 → 时间 = idx/30 |
| 显示档位 | 默认 480p（短边 480px），可选 360/480/720/1080/全尺寸 |
| 标注文件 | 与视频同目录，`<视频名>.yaml`（YAML），UTF-8 无 BOM；旧版 `.txt` 可只读导入 |
| 时间单位 | 秒（浮点，3 位小数） |
| 打包 | `video-annotator(.exe)` + `ffmpeg/` 目录（ffmpeg、ffprobe）+ `fonts/`（中文字体） |
| 打开视频 | 载入后**暂停在首帧**（不自动播放），用户自行点播放 |
| 字体 | 随包 Noto Sans SC（egui 默认字体无中文字形，缺失会显示方块） |
| 日志 | 控制台 + `<配置目录>/logs/annotator.log`，启动时按 1MB 轮转，保留 3 份 |

## 1. 目录结构

```
Cargo.toml
DESIGN.md
src/
  main.rs        入口：解析 ffmpeg、载入设置、启动 eframe
  settings.rs    设置模型 + 用户配置目录读写
  ffmpeg.rs      ffmpeg 路径解析、ffprobe 元信息、解码进程封装
  player.rs      播放引擎：时钟、帧通道、seek / 播放 / 暂停 / 倍速
  annotation.rs  标注数据模型 + 序列化（YAML）+ 区间钳制/拆分规则
  timeline.rs    时间轴控件：标尺、播放头、车道、交互
  app.rs         eframe App：菜单栏、布局、控制条、设置窗口、事件分发
assets/ffmpeg/
  windows-x64/{ffmpeg.exe,ffprobe.exe}
  linux-x64/{ffmpeg,ffprobe}
```

## 2. 设置（settings.rs）

配置目录：
- Windows：`%APPDATA%\VideoAnnotator\settings.json`
- Linux：`$XDG_CONFIG_HOME/VideoAnnotator/settings.json`，未设置则 `~/.config/VideoAnnotator/settings.json`

```json
{ "display_preset": "480p", "ffmpeg_path": "", "snap_distance_px": 10 }
```
- `display_preset`：`360p` | `480p` | `720p` | `1080p` | `full`
- `ffmpeg_path`：为空表示用附带/系统 ffmpeg；非空为 ffmpeg 可执行文件绝对路径（ffprobe 取同目录同名文件）
- `snap_distance_px`：吸附半径（px），默认 `10`，可调 `0`~`200`；`0` 表示不吸附
  - 旧配置文件没有该字段时回退默认值（`serde(default)` + 手写 `Default`）
- 写入：原子写（先写 `.tmp` 再 rename），失败只 log 不 panic

## 3. ffmpeg 集成（ffmpeg.rs）

路径解析顺序：
1. `settings.ffmpeg_path`（非空且存在）
2. `<exe_dir>/ffmpeg/ffmpeg[.exe]`（发布包附带）
3. 环境变量 `VIDEO_ANNOTATOR_FFMPEG`
4. PATH 中的 `ffmpeg`

`ffprobe` 规则：与 ffmpeg 同目录的 `ffprobe[.exe]`；否则退回 PATH。

探针：
```
ffprobe -v error -print_format json -show_format -show_streams <file>
```
取 `format.duration`、`streams[video].width/height/r_frame_rate/avg_frame_rate`。

解码会话（每条播放会话一个进程）：
```
ffmpeg -hide_banner -loglevel error -ss <seek> -i <file> \
       -an -sn -dn -vf "scale=<W>:<H>,fps=30" -pix_fmt rgb24 -f rawvideo -
```
- `W/H`：目标显示档位换算后的偶数尺寸；`full` 用源尺寸（取偶）
- 竖屏（w<h）时按宽度缩放：`W=H, H=-2` 的语义在 Rust 侧算好再传入
- stdout 用 `std::process::ChildStdout` 读取；stderr 单独线程收集用于日志

## 4. 播放引擎（player.rs）

- 读取线程：每次读 `W*H*3` 字节 → 一帧 RGB24 → `sync_channel(capacity=4)` 发送
- 帧缓冲满时 ffmpeg 写阻塞 → 暂停时天然不丢帧
- 状态：`position: f64`（秒）、`playing: bool`、`speed: f64`（1.0 / 2.0 / 3.0）、`duration: f64`
- 播放推进：`position += dt * speed`；消费帧节奏 = 30 * speed 帧/秒（挂钟驱动）
- 暂停：停止消费帧（不杀进程），`position` 冻结
- Seek：杀掉旧进程 → 清空通道 → 以 `-ss position` 重启会话 → 重置挂钟
  - 拖动播放头时由时间轴做 **120ms 节流**，松开时补一次精确 seek，避免每个鼠标移动事件都重启 ffmpeg
- Seek 后刷新画面：seek 会重建解码会话，但暂停状态下 `tick()` 不推进，因此 seek 完成后置 `frame_pending`，
  由主循环用 `poll_frame()`（非阻塞 `try_recv`）取回新位置的一帧并刷新纹理，取到前持续请求重绘
- 播放结束（EOF）：`position = duration`，`playing = false`
- 纹理：RGB24 → `egui::ColorImage::from_rgb` → `TextureHandle::set`
- 首帧：`preroll()` 取一帧用于打开后立刻显示，不推进播放位置

## 5. 标注模型（annotation.rs）

```rust
struct Interval { start: f64, end: f64 }        // end >= start
struct Lane { name: String, color: Color, intervals: Vec<Interval> }
struct Annotation { lanes: Vec<Lane> }
```
规则：
- 新建车道默认名 `标注N`（N = 序号+1），可改名（去重名，空名回退默认名）
- 同一车道区间不重叠：创建/拖边时按起点排序，钳制到相邻区间边界
- **区间最小长度** = `min(视频时长/1000, 1s)`；拖边与新建都不允许短于该值，避免出现 `[1135.683, 1135.683]`
  - 邻居把区间挤死、既撑不开也压不短时：**放弃本次调整并保持原值**，绝不写入违规区间
  - 载入旧文件时统一清洗：空隙允许就撑到最小长度，撑不开的过短区间直接丢弃
- **新建区间钳制**：鼠标按下时刻为 anchor，松开时刻为 mouse；新区间取 anchor 与 mouse 之间、
  并避开同车道已有区间的部分。anchor 落在已有区间内部时，取该区间朝向 mouse 的一侧边界。
  例：已有 `10s~20s`，从 `5s` 拖到 `15s` → 新区间为 `5s~10s`（终点被 clamp 到 10s）
  - 空隙放不下最小长度时**不创建**，拖动预览用警示色提示
- 拖动终点到起点之前 → `end = start`，再按最小长度撑开
- **拆分**：`split_interval(lane, index, at)` 在 `at` 处分成两段，要求 `at` 严格位于区间内部，
  且两段都不短于最小长度，否则不生效
- **去重叠**（菜单 `编辑 → 去重叠`）：从**第二行**起逐行检查，基准集合随行累积
  - 第二行以第一行为基准，第三行以第一+二行为基准，以此类推；第一行永远不动
  - 重叠部分按区间差集裁掉：基准与区间相交 → 保留基准外侧的部分；
    基准在区间内部 → 区间被切成两段；基准覆盖整个区间 → 区间被删除
  - 例：基准 `10s~20s`，区间 `15s~30s` → `20s~30s`；区间 `5s~15s` → `5s~10s`；
    区间 `15s~18s` → 整段删除；区间 `10s~20s`（基准 `15s~18s`）→ 切成 `10s~15s` 与 `18s~20s`
  - 端点相接（`10s` 与 `10s`）不算重叠；裁剪后短于最小长度的碎片丢弃并记日志

序列化（YAML，可读、可手工编辑）：
```yaml
video: 视频名
lanes:
  - name: 标注1
    intervals:
      - [12.345, 20.100]
      - [30.000, 45.500]
  - name: 标注2
    intervals: []
```
- 数值固定 3 位小数；空车道输出 `intervals: []`；无车道输出 `lanes: []`
- 车道颜色**随车道一起存进文件**（`color: "#e41a1c"`）：拖动换行后颜色不变，重新打开文件也不变；
  旧文件没有 `color` 字段或颜色非法时，才按车道下标从固定配色推导
- 文件名 = **视频主干名 + `.yaml`**（追加而非替换扩展名：`2024.01.15.mp4` → `2024.01.15.yaml`，
  避免 `2024.01.15.mp4` 与 `2024.01.20.mp4` 撞成同一个 `2024.01.yaml`）
- 写盘为原子写（先写 `.tmp` 再 rename），UTF-8 无 BOM
- 打开视频时自动载入同名 `.yaml`；若无则尝试旧版 `.txt`（只读导入，保存后写为 `.yaml`）
  - 旧版 `.txt` 的路径沿用老规则（替换扩展名），保证能找到历史文件
- 拖动区间端点、创建区间都会置上"未保存"标记

## 6. 时间轴控件（timeline.rs）

自绘区域（egui painter），高度自适应：
- **标尺行**（约 28px）：刻度 + `HH:MM:SS` 标签；标签间隔按**可见跨度**自适应（1/2/5/10/30/60s）
- **播放头**：标尺上方可拖动的三角指针；拖动 → seek；播放中拖动 → 先暂停再定位
- **节点记号**：橙色菱形，画在标尺行上；点击即把播放指针跳到该记号位置
- **车道行**（每行约 30px）：左侧车道名（可直接编辑）+ 最左边的拖动柄、区间块（不同车道不同颜色）
- **交互**：
  - 空白处按下拖动 → 创建新区间（终点按重叠规则 clamp，见 §5）
  - 点击区间 → 选中（高亮描边，且**比其它区间块大一圈**）
  - 点击车道行空白处或车道名列 → 取消选中
  - 按住车道名左侧的**拖动柄**上下拖动 → 整行换位（拖到第 N 行即落到第 N 行，中间的行依次让位；
    颜色跟着车道走不变）
  - 鼠标位于区间左右边缘 ±4px → 变为缩放光标，拖动调整该端（不越过相邻区间与另一端）
  - `Delete` 键 → 删除选中区间
  - 底部 `+` 按钮 → 新增车道
- **横向视口**（可缩放/滚动，不再是整段时长铺满）：
  - `zoom >= 1.0`，可见跨度 = 时长 / zoom；缩到最小时可见跨度等于总时长，
    即"时间轴不能比窗口长度更短"
  - 鼠标在标注区域上方时，`Alt` + 滚轮以鼠标位置为锚点缩放；鼠标不在标注区域时无效
  - 标注区域最下方绘制横向 scrollbar，可拖动滑块平移视口、点击轨道按比例跳转
  - `zoom > 1` 且播放指针移出可见窗口时，视口自动跟随播放指针；
    用户主动平移/缩放后暂停自动跟随，播放指针回到窗口内即恢复
- 时间→x 映射按可见窗口线性换算（`Viewport::time_to_x` / `x_to_time`）
- **未载入视频时**（`interactive == false`）：不 seek、不新建区间、不拖边，`+` 按钮置灰

### 6.1 高度上限与纵向滚动

- 下方时间轴区域总高度上限 `MAX_TIMELINE_H = 300px`（含标尺与按钮行），增加车道不再撑高窗口
- 车道内容超出可视高度时：车道区内部纵向滚动，并绘制纵向 scrollbar（宽 10px，含滑块）
  - 标尺行与 `+` 按钮行固定不动，只有车道行随滚动偏移平移（车道名列同步平移）
  - 支持鼠标滚轮、拖动滑块、点击滑块外轨道按比例跳转
- 新增车道后自动滚动到底部，保证新车道可见

### 6.2 拖动过程的实时反馈

- 空白处按下拖动时绘制预览块：车道色半透明填充 + 白色描边
- 预览块左上角实时显示区间读数 `起点s → 终点s`；读数显示的是**钳制后**的范围，与最终写入一致
- 拖动区间端点时，同样在该车道行显示当前起止时间
- 读数位置跟随当前区间的实时几何，每帧重算，并钳制在轨道矩形内（超宽时贴左边缘），不会被裁切

### 6.3 左列布局（车道名与新增按钮）

- 车道名列固定在时间轴左侧 `NAME_COL_W = 92px` 内，名字左对齐显示，长名字截断，不越界到轨道区
- 新增车道 `+` 按钮固定在左下角按钮行（车道名列下方），不随车道滚动
- 绘制顺序：先画轨道区（不透明底纹、区间块、播放头），再画左列的车道名与按钮，避免底纹盖住文字与按钮

### 6.4 吸附模式（Snap）

- 控制条上有 `吸附` toggle（运行时状态，不落盘）；开启后**绘制时间区域**时自动对齐到就近目标
- 吸附目标：**播放指针**位置 + 全部**节点记号**
- 判定方式：把鼠标 x 与每个目标的 x 比较，像素距离 **< N**（N = 设置项 `snap_distance_px`，默认 10px）
  即命中；**多个目标同时在范围内时取离鼠标最近的那个**（同距离时优先播放指针）
  - 目标在可见窗口之外不参与吸附
- 作用点：新建时间区域的**起点（按下）**与**终点（拖动中 / 松开）**，以及**拖动已有时间区域端点**时
  - 预览块与最终写入使用同一份吸附后的时间，保证"所见即所得"
  - 拖动端点吸附到播放指针/节点记号时，会打一条 info 日志（原始时刻 + 偏差像素）
- 时间轴每帧由 app 推入 `snap_enabled` 与 `snap_distance_px`（`Timeline::set_snap`），
  状态变化时打一条 info 日志；实际命中时在起点/终点各打一条 info 日志（原始时刻 + 偏差像素）

## 7. 主界面（app.rs）

- **菜单栏**：`文件` 菜单 → 打开文件 / 保存注释 / 退出 / 设置；
  `编辑` 菜单 → 去重叠（从第二行起逐行裁掉与前面各行基准重叠的时间区域，见 §5）
- **布局**（垂直）：
  1. 视频显示区（按显示档位解码，等比缩放居中，黑底）
  2. 控制条：`⏵/⏸` 切换、倍速切换（`1x`/`2x`/`3x` 循环）、`节点`（快捷键 N）、
     `拆分`（快捷键 B）、`吸附` toggle（见 §6.4）、当前时间 / 总时长
  3. 时间轴区（标尺 + 车道），作为底部面板，**高度固定不可拖动调整**
- **拖放打开**：把视频文件从文件管理器拖到视频区域即打开该视频（`DroppedFile::FilePath`）；
  拖拽悬停时在视频区显示提示文字
- **打开文件**：内置文件选择器（egui-file-picker，纯 Rust，无 GTK 依赖）
  - 窗口宽度受限：`min_width 400` / `default_width 560` / `max_width 1000`
  - 路径输入框使用**固定宽度**（220px）：用无限宽度会让输入框吃光整行可用宽度，
    使内容最小宽度超过窗口宽度，窗口无法缩小
  - 文件列表自绘行背景：选中项用选中色填充 + 描边，悬停项用悬停色（`Label::selectable` 只支持文本选择，不绘制高亮）
- **载入标注**：打开视频成功后自动读取同名 `.yaml`（缺失时尝试旧版 `.txt`）并显示，
  载入后清空时间轴选中项与节点记号
- **保存标注**：写入 `<视频名>.yaml`（原子写，UTF-8 无 BOM）；已存在时弹出覆盖确认
- **设置窗口**：显示档位下拉、ffmpeg 路径输入、吸附距离（px，0~50）；确定后若已打开视频则按新档位重新解码
- 快捷键：`Space` 播放/暂停、`Delete` 删除选中区间、`N` 在播放指针处加节点记号、
  `B` 按播放指针拆分选中区间、`Ctrl+O` 打开、`Ctrl+S` 保存
  （输入框获得焦点时 `Space`/`N`/`B` 不生效）

## 8. 日志

`log` + `env_logger`：ffmpeg 启动/退出、解码帧数、seek、设置读写、标注保存全部打日志；
文件日志写入配置目录 `logs/annotator.log`（滚动 1MB×3）。

## 9. 构建与发布

| 平台 | 工具链 | 产物 |
|---|---|---|
| Windows x64 | VS 2022 Build Tools (MSVC) + `x86_64-pc-windows-msvc` | `release/video-annotator.exe` + `release/ffmpeg/*.exe` |
| Linux x64 | WSL Ubuntu 24.04 + `x86_64-unknown-linux-gnu` | `release-linux/video-annotator` + `release-linux/ffmpeg/*` |

附带 ffmpeg 来源：Windows 用 gyan.dev release-essentials，Linux 用 johnvansickle 静态 amd64。
