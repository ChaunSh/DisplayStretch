# DisplayStretch 架构设计

## 1. 目标与边界

DisplayStretch 通过 WGC 获取屏幕、窗口或虚拟屏的纹理，在 GPU 上进行几何预变形，再通过无边框置顶窗口输出到独立桌面。预览和输出均在本机运行，画面不写入磁盘。

核心不变量：

1. A1 自动模式优先使用内置屏，找不到时回退到物理主屏。只自动选择唯一且与信号源不同的外接目标，手动选择具有优先权。
2. 正式输出的捕获与显示在同一线程、同一 D3D11 设备上完成。面板使用独立设备和独立的预览会话。
3. 捕获帧只在显存中流转：WGC 纹理 → Shader Resource View → Pixel Shader → 交换链，无 staging/CPU 读回。
4. 逃生热键线程独立于 UI 与引擎：即使引擎繁忙，也能先隐藏全屏窗口，再由引擎释放资源。
5. 所有 Win32/COM/D3D11/WGC `unsafe` 调用收口在平台适配层（以及窗口消息/热键注册的少量边界胶水）内。

### 0.2.0 显示拓扑与实时预览

- `connected_displays` 合并 GDI 活动桌面和 `QDC_ALL_PATHS` 中已连接的物理目标。同一接口的多个候选源只显示一次。没有独立桌面的屏幕宽高记为零，不能用作当前捕获句柄。
- `prepare_desktop` 在输出和校准前固定目标接口，检查共享源或桌面原点重合的复制路径。需要扩展时先校验保存的配置，再请求 `SDC_TOPOLOGY_EXTEND`，随后按适配器 LUID 和目标 ID 重新定位。输出期间监测源、目标和桌面位置。停止或启动失败后按保存的路径和模式恢复，若物理布局另有变动则保留新布局。
- `src/ui/live.rs` 为首页两张卡片分别使用 WGC 和 SDR 纹理。每路按约 15 FPS 取最新帧，持有该帧直到 egui 注销对应的纹理。预览不读取输出引擎的帧池。切换设备、离开首页、暂停、最小化和关闭窗口会释放相应的帧及会话。
- 控制面板在预览和输出时使用 `WDA_EXCLUDEFROMCAPTURE`，避免捕获预览窗口自身。若输出覆盖了面板所在屏幕，优先将面板移至另一块处于活动状态的内置屏。

## 2. 线程与进程模型

```
进程 (asInvoker，普通用户)
│
├─ UI / 托盘线程（进程主线程，src/ui）
│   ├─ Shell_NotifyIconW 托盘图标与右键菜单
│   ├─ 按需创建的控制面板 Win32 窗口 + egui::Context
│   ├─ 独立 SDR D3D11 device / flip-discard swap chain / egui-directx11::Renderer
│   └─ 关闭面板 → DestroyWindow → 丢弃整个 PanelState（窗口、swap chain、device、字体、egui）
│
├─ capture-render-engine 线程（src/engine）
│   ├─ 拥有 ActiveSession：OutputSurface + WGC CaptureSession
│   ├─ 状态机 Idle / Starting / Running / Calibrating / Stopping / Error
│   ├─ 每帧读取共享 AppSettings（边距、k、旋转、四角点、滤镜）
│   └─ 发布 EngineSnapshot（状态、性能、日志、显示器/窗口列表、VDD 状态）
│
├─ hotkey-watchdog 线程（src/hotkey）
│   ├─ 自建消息队列，RegisterHotKey 四个系统级热键（默认 Ctrl+Alt+Shift+Esc 为逃生）
│   ├─ 逃生：置 escape 原子标志 + PostMessage(WM_APP_ESCAPE) + ShowWindowAsync(SW_HIDE)
│   └─ 其他热键：向引擎通道发送 ToggleOutput / ToggleModeAb / StartCalibration
│
└─ 按需 UAC 子进程：displaystretch.exe --vdd-helper ...
    ├─ 仅 HELPER 路径需要管理员权限
    ├─ 写 C:\VirtualDisplayDriver\vdd_settings.xml（备份 + 临时文件 + 原子替换）
    └─ 通过命名管道发送官方 VDD 控制命令
```

线程间通信：

- `std::sync::mpsc::Sender<EngineCommand>` / `Receiver<EngineCommand>`：UI 与热键线程向引擎发送结构化命令。
- `SharedControl { settings: Arc<Mutex<AppSettings>>, snapshot: Arc<Mutex<EngineSnapshot>>, escape_requested: AtomicBool, overlay_hwnd: AtomicIsize }`。
- UI 直接修改 `settings`：几何参数就是“实时值”，引擎每帧读取；HDR 开关等结构性设置在下次开始输出时生效。
- 引擎不直接操作 egui；它只写 `snapshot`，UI 每个重绘周期读取。
- 逃生路径是无锁的：`escape_requested` 为原子布尔，`overlay_hwnd` 为原子整数（引擎发布，UI/热键只读）。

## 3. 目录与职责

| 路径 | 层 | 职责 |
| --- | --- | --- |
| `src/calibration.rs` | 业务/数学 | 边距安全钳制、`k`/`R_led`、fit/fill 反变换、旋转、8 像素对齐虚拟分辨率、3×3 单应性求解/求逆与测试 |
| `src/model.rs` | 共享模型 | `OutputMode`、`AppSettings`、`Profile`、`DisplayInfo`、`EngineCommand`、`EngineSnapshot`、热键/VDD/日志类型 |
| `src/profile_store.rs` | 数据访问 | `%LOCALAPPDATA%\DisplayStretch` 下的 JSON 设置/Profiles、损坏回退、归档保护、导入导出、原子写入 |
| `src/engine.rs` | 业务 | 捕获/渲染引擎线程、状态机、源/目标校验、热断连检测、窗口最小化/关闭检测、校准四角拖动、VDD 生命周期、性能统计 |
| `src/platform/display_topo.rs` | 平台 | `EnumDisplayMonitors` + `QueryDisplayConfig` + `IDXGIFactory6`；HDR/SDR 白电平；窗口枚举；“闪现编号”覆盖层 |
| `src/platform/capture_wgc.rs` | 平台 | WGC 帧池/会话，`CreateFreeThreaded`，硬件光标，B8G8R8A8 或 R16G16B16A16_FLOAT，零拷贝直出 D3D11 纹理 |
| `src/platform/render_d3d11.rs` | 平台 | 目标 GPU LUID 绑定、WS_POPUP 置顶窗口、flip-discard 交换链、FXC 运行时 HLSL 编译、SDR/scRGB 管线 |
| `src/platform/runtime.rs` | 平台 | DPI 感知初始化、窗口状态/捕获保护查询、光标/修饰键轮询、错误对话框 |
| `src/platform/vdd_bridge.rs` | 平台 | 官方 VDD 检测、XML 更新、UTF-16LE 命名管道命令、提权 helper、UAC 启动与超时 |
| `src/hotkey.rs` | 平台边界 | 独立看门狗线程、热键解析/注册/回滚、逃生三保险 |
| `src/ui/**` | UI | Win32 托盘、按需创建的 Win32 + egui + egui-directx11 面板、主题、系统字体、输入翻译 |
| `shaders/render.hlsl` | GPU | 捕获帧反变形、旋转、滤镜（Bilinear / Catmull-Rom / Lanczos3）、HDR/SDR 转换 |
| `shaders/calibration.hlsl` | GPU | 程序化校准层：网格、参考框、内切椭圆（物理圆）、双色描边边线、透视四边形与手柄 |
| `src/main.rs` | 入口 | CLI、`--diagnose`、`--smoke-calibration`、helper 分发、线程装配与退出清理 |

## 4. 几何模型

所有坐标以 HDMI **输出光栅**归一化：左上角 `(0,0)`，右下角 `(1,1)`。

### 4.1 边距与有效区

用户输入 `L, R, T, B ∈ [0, 0.5)`（实际安全钳制到 `[0, 0.45]`，对边之和 `≤ 0.90`，防止零尺寸或倒置视野）：

```
w = 1 - L - R
h = 1 - T - B
W_eff = W_out * w
H_eff = H_out * h
active = { x: L, y: T, width: w, height: h }   // 输出光栅归一化
```

`W_eff × H_eff` 是 LED 处理器可见/有效区域在 HDMI 光栅中对应的像素尺寸。边距外的区域只输出纯黑。

### 4.2 物理横向拉伸系数 `k` 与 LED 物理宽高比

校准层绘制一个中心参考框，其在光栅中的宽高比就是输入 `reference_aspect`（默认 1.0）。用户调节它，直到在 LED 实体墙上看起来是正方形：

```
k = h_box / w_box = 1 / reference_aspect
R_led = k * (W_eff / H_eff)
```

- `k > 1`：LED 处理器把横向拉宽，参考框需要在光栅里预先压窄（`reference_aspect < 1`）。
- `k < 1`：LED 在横向上相对压缩（高瘦屏），参考框需要预先拉宽。
- 参考框的内切椭圆在光栅中通常是椭圆，经 LED 的 `k` 横向拉伸后应成为物理圆；这是判断 `k` 是否准确的主要视觉依据。
- 参考框宽高比安全范围 `[0.25, 4.0]`，即 `k ∈ [0.25, 4.0]`。

### 4.3 模式 A1 / A2 / A3：保留比例，允许黑边（Fit）

源经顺时针旋转后的宽高比为 `A_oriented`（90°/270° 交换宽高）。为了在物理 LED 上最大且不变形地显示：

```
物理可用区 = (k * W_eff) × H_eff          // LED 物理宽高比 R_led
A_oriented ≥ R_led：物理宽度占满，物理高度 = k * W_eff / A_oriented
否则：              物理高度占满，物理宽度 = A_oriented * H_eff
```

转换回输出光栅：

```
内容光栅宽度 = 物理宽度 / k / W_out     // 归一化
内容光栅高度 = 物理高度 / H_out
内容框在 active 内居中
```

这样内容在**物理 LED 墙**上的宽高比等于源比例；未被内容覆盖的有效区填黑。`render_plan()` 生成输出 `uv → q` 的逆仿射矩阵（3×3 的左上 2×3 部分）。

### 4.4 模式 B：宽幅虚拟屏满铺（Fill canvas）

1. 根据 `R_led`、旋转与目标输出分辨率计算虚拟屏整数分辨率（见 4.5）。
2. 虚拟屏是独立的 Windows 扩展显示器，其画面由 WGC 捕获。
3. Shader 把整个虚拟画布映射到整个有效区：`q.x/q.y` 分别由输出有效区的 `x/y` 独立归一化；这允许微小非等比缩放，用以吸收 8 像素取整残差。
4. 物理上最终宽高比恒为 `R_led`，虚拟画布与它的相对偏差只剩 8 像素取整（以及手动覆写）引入的极小量。

### 4.5 模式 B 自动分辨率与 8 像素对齐

```
若旋转后物理 LED 宽高比 R_led ≥ 16:9：
    高 = 1080；宽 = round8(1080 * R_led)      // 保留高清短边
否则：
    宽 = 1920；高 = round8(1920 / R_led)      // 保留高清长边
若旋转为 90°/270°：在计算前取 R_oriented = 1 / R_led，
                   使旋转之后的源画布匹配物理 LED 宽高比。
```

- `round8(v) = ((v + 4) / 8) * 8`（四舍五入到最近的 8 的倍数）。
- 结果超出 VDD 安全范围（宽 `640..7680`、高 `360..4320`、宽高均为 8 的倍数、像素总数 `≤ 7680×4320`）时，按比例缩小到范围内并微调 8 像素步长；若仍无法满足最小尺寸/比例则返回明确错误，要求手动覆写或放宽几何参数。绝不发出非法模式。
- 模式 A3 仅允许标准 16:9 且 `≥ 1280×720`，最大 `7680×4320`。
- 手动覆写（`b_auto = false`）同样必须通过上述安全校验。

示例：目标输出 1920×1080、无黑边、`k = 2` → `R_led = 32:9` → 模式 B 虚拟屏 `3840×1080`。

### 4.6 旋转

输出画面顺时针旋转 0°/90°/180°/270°。Shader 用逆旋转从旋转后的画布坐标 `q` 采样原来源：

| 输出旋转 | 逆采样 `source_uv(q)` |
| --- | --- |
| 0° | `(q.x, q.y)` |
| 90° CW | `(q.y, 1 - q.x)` |
| 180° | `(1 - q.x, 1 - q.y)` |
| 270° CW | `(1 - q.y, q.x)` |

### 4.7 可选四点透视（Homography）

- 四个角点按 `TL, TR, BR, BL` 顺序，均为输出归一化坐标，要求位于 `[0,1]^2`、构成无自交的凸四边形且面积非零。
- 求解单位正方形 `(u,v) → 四边形 (X,Y)` 的 3×3 透视矩阵：固定 `h33=1`，对 4 组角点建立 8 个线性方程，用带部分主元的高斯消元求 `[a,b,c,d,e,f,g,h]`，再求 3×3 逆矩阵。
- `render_plan` 输出逆矩阵；Shader 用 `q_h = H⁻¹ · [u,v,1]^T` 做逐像素透视逆映射，仅当 `q ∈ [0,1]^2` 时采样，否则输出黑。
- 校准层用同一逆矩阵把参考图形投影到四边形内，并额外绘制四边形边线与四个手柄；驱动/引擎每帧轮询鼠标左键与光标位置，在 30 px 命中半径内拖动最近的归一化角点（结果钳制到 `[0,1]` 并写回共享校准）。无效四边形时校准图形回退到无透视映射并提示，不崩溃。
- 启用透视时 UI 的“吸附到当前画面”把四角设到当前 Fit/Fill 内容框，避免画面跳变。

## 5. 渲染管线

### 5.1 设备与交换链

- 目标 GPU 由 `DisplayInfo.key.adapter_luid` 决定：`IDXGIFactory6::EnumAdapterByLuid` → `D3D11CreateDevice(adapter, D3D_DRIVER_TYPE_UNKNOWN, BGRA_SUPPORT)`。输出窗口、WGC 捕获会话、Shader 都在该设备上。
- 输出窗口：`WS_POPUP | WS_VISIBLE`，`WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`，`SetWindowPos(HWND_TOPMOST)`，定位到目标显示器的物理桌面矩形。
- 交换链：`DXGI_SWAP_EFFECT_FLIP_DISCARD`，2 个缓冲，无 MSAA，`DXGI_SCALING_STRETCH`，`DXGI_ALPHA_MODE_IGNORE`；`MakeWindowAssociation(NO_ALT_ENTER)`。
- SDR：`DXGI_FORMAT_R8G8B8A8_UNORM`。
- HDR：仅当“用户请求 HDR + 目标 `hdr_supported` + 目标 `hdr_enabled` + 交换链 `R16G16B16A16_FLOAT` 创建成功 + `CheckColorSpaceSupport(RGB_FULL_G10_NONE_P709)` 报告支持 + `SetColorSpace1` 成功”时启用 scRGB。任一条件失败都会回退 SDR，并将具体原因写入 `EngineSnapshot.color_fallback_reason` 与日志。
- `Present(1, 0)` 与显示刷新同步。性能统计中的“单帧 ms”是提交耗时（常量上传 + draw call，不含 Present 的垂直同步等待）；FPS 是实际呈现速率。

### 5.2 捕获 (WGC)

- 显示器：`IGraphicsCaptureItemInterop::CreateForMonitor`（经 `RoGetActivationFactory` 获取）；窗口：同一 interop 的 `CreateForWindow`（或在需要时 `TryCreateFromWindowId`）。
- 帧池用调用者 D3D11 设备包装的 `IDirect3DDevice` 创建，尝试 `CreateFreeThreaded`，Windows 10 2004+ 可用；帧通过 `TryGetNextFrame` 拉取（事件句柄只用于标记帧可用）。每个 `CapturedFrame` 保持 WinRT 帧存活直到该帧渲染完毕，随后立刻释放回帧池。
- 优先请求 `R16G16B16A16_FLOAT`（HDR/scRGB）；创建失败时自动退回 `B8G8R8A8_UNORM`。`SetIsCursorCaptureEnabled(true)` 合成硬件光标；尝试关闭黄色捕获边框（系统策略可能仍强制显示，属已知 Windows 行为）。窗口尺寸变化时重建帧池。
- 捕获会话不使用 CPU 暂存纹理，不写截图/缓存。帧格式通过 `CapturedFrame::pixel_format` 告诉 Shader。

### 5.3 像素映射与滤镜

全屏三角形顶点着色器不使用顶点缓冲；`VSMain` 生成的 `uv` 以左上角为原点。捕获 PS：

1. `q = (inv_map · [uv.x, uv.y, 1, 0]ᵀ).xy`；若 `q` 超出 `[0,1]²` → 输出黑（黑边）。
2. 按旋转表得到原始来源 `source_uv`。
3. 三种采样均在**线性光**中进行，避免 sRGB 空间滤波造成暗边/光晕：
   - Bilinear：4 个点采样 + 双线性插值（边界 clamp）；
   - Bicubic：4×4 Catmull-Rom 权重；
   - Lanczos：6×6 Lanczos3 权重。
   - 点加载通过 `Texture2D.Load` 完成，边界 clamp，不依赖采样器状态。
4. 色彩转换：
   - 源 SDR（BGRA8，按 sRGB 解码）；源 HDR（WGC FP16，按 scRGB 线性，1.0 = 80 nits）。
   - 输出 HDR scRGB：HDR 源直通 `linear`；SDR 源 `linear * (sdr_white_nits / 80)`。裁剪到 `[0, 64]`。
   - 输出 SDR：HDR 源 `linear * (80 / sdr_white_nits)` 后 sRGB 编码；SDR 源线性化滤波后再 sRGB 编码。HDR→SDR 是明确标注的裁剪回退，不是 HDR 直通。
- `DISPLAYCONFIG_SDR_WHITE_LEVEL` 原始值按微软公式 `nits = raw / 1000 * 80` 换算（raw 1000 → 80 nits）。`sdr_white_nits` 低于 40 或高于 1000 时在渲染器内钳制。

### 5.4 校准层 (无 egui)

`OutputSurface::render_calibration` 使用 `PSCalibration`，不创建 egui 上下文，不加载字体：

- 深色中性背景 + 每 1/8 的细网格；
- 中心参考框（宽高比 `ref_aspect`）与内切椭圆（双色高对比描边：黑色晕圈 + 白色/强调色核心）；
- 中心小十字（暖色）；
- 有效区四条边的白/黑双色描边参考线；
- 透视启用时：四边形边线、四个角点手柄，选中的手柄更大且为橙色。

HDR 输出时所有“SDR 白”参考色乘以 `sdr_white_nits / 80`；黑色保持 0，因此校准线亮度对应 Windows 设置的 SDR 白电平，不会刺眼过曝。

### 5.5 滤镜与几何实时生效

引擎每帧从共享 `AppSettings` 重新读取校准和采样滤镜：边距、参考框、旋转、四角点、滤镜在运行/校准中立即生效。HDR 开关和目标分辨率因涉及交换链/虚拟屏重建，在下次开始输出时生效（UI 给出相应提示）。

## 6. 引擎状态机

```
Idle ──Start(mode)──▶ Starting ──成功──▶ Running (A1/A2/A3/B)
  ▲                        │失败                │
  │                        ▼                    ├─Stop/热键/菜单 ─▶ Idle（释放全部）
  │                      Error ◀──健康检查失败───┤
  │                        │ 用户清除/重新开始     ├─SwitchMode ─▶ Stopping → Starting
  └────────────────────────┴─────────────────────┘
Idle ──StartCalibration──▶ Starting ─▶ Calibrating (程序化 Shader) ─Stop─▶ Idle
```

- `try_start_output` 是事务式准备：校验目标/源 →（A3/B）确保 VDD → 创建输出面 → 启动 WGC → 成功后才把 `ActiveSession` 发布为 Running。任何一步失败都回滚新建资源（包括本次新启用的 VDD）。
- 引擎每 1 秒重新枚举显示拓扑：目标消失 → `Error`（“目标显示器已断开”）；目标分辨率变化 → 安全停止并提示。
- A2 每 250 ms 检查窗口状态：关闭、不可见、最小化、捕获保护（`GetWindowDisplayAffinity` 为 `WDA_MONITOR` 或 `WDA_EXCLUDEFROMCAPTURE`）都会明确停止并提示。WGC `Closed` 事件/错误同样进入 `Error`，不会无声黑屏或崩溃。
- WGC 无帧超过 2 秒会给出“捕获尚未产生画面（可能被遮挡或受 DRM/HDCP 保护）”的日志/状态提示。注意：WGC 对某些 DRM/HDCP 保护表面只返回黑色帧而不返回错误；由于项目禁止 CPU 读回捕获像素来检测黑帧，无法在不违反零拷贝/隐私约束的前提下 100% 区分“受保护黑帧”与“源本身是黑色”。这是有意的限制，见 README。
- 显卡设备丢失、Present 失败 → 安全停止、释放资源、进入 `Error`，用户可清除后重试。
- 校准模式下不创建捕获会话；按 `Present(1,0)` 驱动重绘。四个透视手柄由引擎线程轮询光标/左键并在窗口客户区内命中，拖动更新 `settings.calibration.quad`（规范化 `[0,1]` 并做安全钳制），UI 下一帧读到新值。

## 7. 官方 VDD 桥接

参考实现（截至 2026-12-17）来自 [VirtualDrivers/Virtual-Display-Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) 的 `master`：

- 配置文件：`C:\VirtualDisplayDriver\vdd_settings.xml`
- 控制管道：`\\.\pipe\MTTVirtualDisplayPipe`
- 主要元素：`<monitors><count>`, `<gpu><friendlyname>`, `<resolutions><resolution>{width,height,refresh_rate}`, `<global>`。
- 管道读取 UTF-16LE `wchar_t` 命令：`PING`、`RELOAD_DRIVER`、`SETGPU "<DXGI 显卡描述>"`、`SETDISPLAYCOUNT <n>`。官方当前版本用 `SETDISPLAYCOUNT` / `SETGPU`；旧式 `DISPLAY_COUNT:n` 仅通过协议兼容开关提供（详见 `vdd_bridge.rs` 顶部与 README）。
- 启用流程：普通权限主程序 → 校验已就绪 → `ShellExecuteExW("runas", "--vdd-helper ...")` → 提权 helper 校验参数/权限 → 备份并原子更新 XML → 管道命令 →（best-effort）重启 VDD 设备使新 XML 重新加载 → 主程序轮询拓扑等待新的虚拟显示器出现。
- 禁用流程：直接尝试管道命令，不主动弹 UAC；失败会明确记录，虚拟屏可能残留时有提示，可在 Windows 显示设置手动关闭。
- GPU 亲和：VDD 通过 **DXGI 适配器描述字符串**选择渲染 GPU，而非 LUID；桥接层把目标 `DisplayInfo.adapter_name` 作为 `gpu_friendly_name` 传入，并以 LUID 做后续同卡判断。若虚拟屏实际 LUID 与目标不同，`single_gpu=false` 且产生跨显卡告警。
- VDD 的 32 模式上限 / 冗余清理：helper 只保留请求的安全分辨率并校验数量上限，去重，保留无关 XML 节。管道/XML 更新可能受驱动版本影响，见 README 的限制说明。

权限：进程清单为 `asInvoker`、`uiAccess=false`；没有 `requireAdministrator`。只有 `--vdd-helper` 子命令会请求 UAC。详情见 `docs/VDD.md`（最终由实现补充）。

## 8. 安全、隐私与失败恢复

- 配置值均有上下界：边距、参考宽高比、虚拟分辨率/刷新率、四角点在几何模块中钳制；非法角度/点阵回退不崩溃。
- 配置文件损坏时只在内存回退默认值并警告；不覆盖原文件。之后首次保存前会把损坏原文归档为 `*.invalid-<timestamp>.json`。
- 所有日志只包含状态与技术参数（显示器名、LUID、分辨率、错误文本），不包含捕获像素或屏幕内容。
- 输出窗口被隐藏/销毁后立即释放捕获与交换链；VDD 虚拟屏在正常停止/退出时按 `disable_on_exit` 选项处理，在逃生/故障/切换时额外尝试关闭以避免幽灵副屏。
- 没有管理员常驻、没有网络、没有遥测、没有自启动注册表修改、没有服务安装。

## 9. 测试策略

- 纯函数单元测试：校准数学、k/R_led、fit/fill、旋转、8 像素取整与残余误差、单应性求解/求逆/病态输入、虚拟分辨率校验、配置往返/损坏/缺字段/越界/导入导出、热键解析。
- GPU 单元测试（无需窗口）：FXC 在测试中编译真实 HLSL、常量缓冲区布局与 HLSL 对齐一致。
- 硬件冒烟（显式运行，不参与默认 `cargo test`）：真实 GPU 创建输出面并绘制校准层、真实 WGC 捕获主屏并与 Shader 绑定。见 README “测试记录”。
- 实机手动清单：多屏编号、A1/A2/A3/B 切换、校准、热插拔、最小化/关闭、UAC 取消、VDD 未装、HDR 显示器、PPT 演讲者视图、关闭面板后的资源释放。当前机器能验证与不能验证的项目在 README 中明确区分。
