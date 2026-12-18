# Video Annotator · 视频标注工具

跨平台（Windows x64 / Linux x64）Rust GUI 视频标注工具。
纯 Rust 界面（egui/eframe）+ 外部 ffmpeg 解码，**只显示画面、不播放声音**。

![界面截图](docs/screenshot.png)

## 功能

- 菜单栏 `文件`：打开文件 / 保存注释 / 退出 / 设置
- 打开视频后按设置档位解码显示（默认 480p，即短边 480px），档位：360p / 480p / 720p / 1080p / 全尺寸
- 视频下方控制条：播放 / 暂停 / 2 倍速，右侧显示当前时间与总时长
- 控制条上的 `吸附` 开关：开启后，在标注行拖动绘制时间区域时，靠近播放指针或节点记号会自动对齐（多个目标时吸附到离鼠标最近的那个）
- 时间轴：
  - 顶部标尺显示 `HH:MM:SS`，标尺上方有可拖动的播放头，拖动即跳转画面；**播放中拖动会先自动暂停**
  - 下方是多行标注行，点 `+` 新增一行；默认名 `标注1`、`标注2`…，可双击改名
  - 在标注行空白处**按住左键拖动**创建区间（终点早于起点时终点=起点）
  - 同一标注行的区间**不允许重叠**
  - 点击区间选中，按 `Delete` 删除
  - 鼠标移到区间左右边缘可拖动，调整起点/终点
- 保存注释：与视频同目录，`<视频名>.txt`

### 标注文件格式

```
视频名，标注1：[[12.345，20.100], [30.000，45.500]]，标注2：[[0.000，5.000]]
```

- 时间单位为秒，固定 3 位小数
- 区间内起点与终点之间用全角 `，`；区间之间用半角 `, `；车道之间用全角 `，`
- 空车道输出 `标注2：[]`

## 设置

设置保存在系统默认用户目录：

| 平台 | 路径 |
|---|---|
| Windows | `%APPDATA%\VideoAnnotator\settings.json` |
| Linux | `$XDG_CONFIG_HOME/VideoAnnotator/settings.json`（未设置则 `~/.config/VideoAnnotator/settings.json`） |

可配置项：显示分辨率档位、自定义 ffmpeg 可执行文件路径、吸附距离（px，默认 10，可调 0~50）。

## ffmpeg

程序按以下顺序查找 ffmpeg：

1. 设置中手动指定的路径
2. 可执行文件同级目录下的 `ffmpeg/` 目录（发行包自带）
3. 环境变量 `VIDEO_ANNOTATOR_FFMPEG`
4. `PATH` 中的 `ffmpeg`

发行包已内置 ffmpeg / ffprobe（BtbN 每日构建版）。

> 仓库**不包含**随包 ffmpeg 二进制（体积约 1.2GB，已在 `.gitignore` 中排除）。
> 需要自行把 `ffmpeg.exe` / `ffprobe.exe` 放入 `assets/ffmpeg/windows-x64/`（Linux 版放入 `assets/ffmpeg/linux-x64/`），
> 打包脚本会从该目录复制到 `dist/`；运行程序时若找不到随包 ffmpeg，会回退到系统 `PATH` 中的 ffmpeg。

## 构建

```powershell
# Windows x64
powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1
```

```bash
# Linux x64（在 Linux 或 WSL 中）
bash scripts/build-linux.sh
```

产物目录：

- `dist/windows-x64/video-annotator.exe` + `dist/windows-x64/ffmpeg/*.exe` + `dist/windows-x64/fonts/NotoSansSC.ttf`
- `dist/linux-x64/video-annotator` + `dist/linux-x64/ffmpeg/*` + `dist/linux-x64/fonts/NotoSansSC.ttf`

`fonts/` 里是随包的中文字体（egui 默认字体不含中文字形，缺了界面会显示成方块）。

## 快捷键

| 快捷键 | 作用 |
|---|---|
| `Space` | 播放 / 暂停 |
| `Delete` | 删除选中的区间 |
| `Ctrl+O` | 打开文件 |
| `Ctrl+S` | 保存注释 |

## 日志

日志写入用户配置目录下的 `logs/annotator.log`，同时输出到控制台。

## 目录结构

```
src/
  main.rs        入口：日志初始化、设置载入、启动 eframe
  app.rs         界面装配：菜单栏、布局、控制条、设置窗口、文件浏览
  timeline.rs    时间轴控件：标尺、播放头、车道、交互
  annotation.rs  标注数据模型与文本序列化
  player.rs      播放引擎：ffmpeg 解码子进程 + 帧通道 + 时钟
  ffmpeg.rs      ffmpeg/ffprobe 路径解析、元信息探测、尺寸换算
  settings.rs    设置模型与配置文件读写
```

设计细节见 [DESIGN.md](DESIGN.md)。
