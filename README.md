# DisplayStretch

**在 Windows 端对 LED 视频处理器的强制拉伸 / 边缘裁切做 GPU 几何预补偿。**

DisplayStretch 从屏幕、指定窗口或 VDD 虚拟扩展屏实时捕获画面，在 GPU 上做反拉伸、边距映射、旋转和四点透视，通过无边框窗口全屏输出。程序在本地工作，不保存桌面图像。

目标平台：Windows 10 2004+ / Windows 11 x64（HDR 需要 Windows 11 23H2+ 与支持 HDR 的目标显示器；本机为 Windows 11 x64，已验证 scRGB FP16 输出）。

## 安装和方向检查 · 0.2.0

请先从系统托盘退出旧版，再运行 `dist\DisplayStretch-0.2.0-windows-x64-Setup.exe`。安装程序只安装当前用户的应用，卸载保留配置。A1 和 A2 无需驱动，A3 和 B 另需 VDD。

1. **输出控制**左侧显示信号源，右侧显示目标屏当前桌面。开始输出后，右侧可看到 Windows 实际送往目标屏的画面。LED 视频处理器后续做的拉伸和裁切仍需在现场观察。
2. **A1 屏幕镜像**优先选择笔记本内置屏，即使外接显示器是 Windows 主屏。没有内置屏时优先使用物理主屏。只有一个可用的外接目标时自动选择，多台时请用右侧下拉菜单指定。手动选择可随时切回自动，A1 禁止重复选择同一块屏幕。可点“识别屏幕”核对活动屏编号。
3. **几何校准**集中显示测试图样、旋转和几何参数。选择 **0°** 后点“进入校准”，确认橙色 **上（UP）** 位于顶部中央且文字正向可读。旋转 90°、180°、270° 时文字依次移到右、下、左。完成后点“完成校准”。
4. **开始输出**会检查独立桌面。处于复制或单屏模式时，已连接但没有独立桌面的屏幕会标为“待扩展”。程序会尝试切换为 Windows 扩展模式并重新定位两块屏幕。无法取得所需桌面时取消输出并给出提示。A3 和 B 还会按预设附加独立虚拟屏。
5. **停止输出**、紧急停止、启动失败或正常退出时，程序会尝试恢复自行切换前的显示布局。原本已经扩展时不会重复切换。用户另行调整了布局或设备连接发生变化时保留当前布局，详见事件日志。
6. **暂停预览**只暂停首页的实时画面，选项会保存。切换页面、最小化或关闭面板也会释放预览会话，正式输出独立运行。为避免递归镜像，预览或输出期间控制面板会请求从 Windows 屏幕捕获中排除。需要截取面板时，可先停止输出并暂停预览。

[查看渲染器绘制的 0° 校准测试图](docs/screenshots/calibration-0deg.png)

## 1. 功能与原版验收记录

以下表格记录 0.1.0 的验收范围，0.1.1 的回归验证见第 10 节。

| 范围 | 实现 | 本机验证 |
| --- | --- | --- |
| P0 显示器枚举、手动目标、闪现编号、二次确认 | 完成 | 真实拓扑 2 屏、LUID/刷新率/HDR 字段正确；界面手动选屏与确认流程通过 |
| P0 校准（边距、k、旋转、参考框/内切椭圆、双色参考线） | 完成 | 真实 GPU 上 SDR 与 scRGB FP16 均渲染成功；界面键盘微调与 Enter/Esc 流程通过 |
| P0 模式 A1 主屏镜像 | 完成 | 真实 3840×2160 主屏 → 3200×2000 内置屏，WGC + Shader + 置顶输出成功；热键处理器触发后立即隐藏并释放 |
| P0 模式 A2 窗口捕获 | 完成 | 通过界面选择真实顶层窗口并运行 A2，单卡零拷贝路径正常；关闭/标题变化的错误提示也实际触发 |
| P0 全局逃生热键 + 托盘 + 关闭面板释放 UI 资源 | 完成 | 4 个热键注册成功；向看门狗线程投递已注册 `WM_HOTKEY` 消息后输出停止；关闭面板后内存下降，重新打开恢复；托盘退出与面板退出均实际运行 |
| P1 VDD 桥接、模式 A3/B、LUID/同卡绑定 | 完成 | 本机已安装官方已签名 VDD **26.12.3.103**；`--vdd-helper probe` 返回退出码 0（`installed=true / pipe_reachable=true / config_present=true`）；真实 UAC 下 `--vdd-helper apply` 写入 `1920×1080@60`（A3）与 `2592×1080@60`（B）并经 `pnputil /restart-device` 重载均返回退出码 0；A3（64.7 FPS，0.018 ms）与模式 B（64.5 FPS，0.018 ms）均跑通真实扩展虚拟屏附加 → WGC 捕获 → D3D11/HLSL 输出 → `single_gpu=true / zero_copy=true` → 紧急停止并从桌面分离虚拟屏（0 幽灵副屏残留）；未安装/非管理员保护同样已验证；**未实测 PowerPoint 演讲者视图与真机取消 UAC** |
| P1 场地配置 Profiles | 完成 | 界面保存真实生成 `profiles.json`；应用配置、导出/导入合并（自动 `(导入 N)` 后缀）、内联删除确认、深色/系统主题和滤镜切换均实际验证；损坏回退/越界钳制由单元测试覆盖 |
| P1 HDR / 采样滤镜 | 完成 | 真实 WGC FP16 HDR 捕获 → FP16 scRGB HDR 输出通过；HDR→SDR 与强制 HDR 回退 SDR（非 HDR 目标）通过；三种滤镜 HLSL 编译通过 |
| P2 四点透视 | 完成 | 单应性求解/非法四边形测试通过；界面输入导致非法四边形时显示错误并回退；吸附恢复有效；副屏鼠标拖动代码已实现但本机未用物理鼠标实拖 |
| P2 自定义热键 / 性能浮层 | 完成 | 4 个热键实际注册并显示；自定义 `Ctrl+Alt+Shift+F10` 的应用与恢复默认经界面实机验证（期间发现并修复“重载前未注销旧 ID”的缺陷，并新增真实系统热键回归测试）；性能浮层随输出显示实时 FPS/ms/色彩/路径 |
| 自动验证 | — | `cargo test` **99 passed**；1 个显式真实全局热键注册回归测试 passed；6 个显式硬件测试全部在真机上通过（含 A3 `1920×1080`、模式 B `2592×1080` 与 WinRT MTA 退出回归）；`cargo clippy --all-targets -- -D warnings` 与 `cargo fmt --check` 通过；Debug、Release 构建成功 |

**没有完成实机验收的项目**：PowerPoint 演讲者视图实际投屏、UAC 对话框点击“取消”的现场交互；物理键盘实际按下全局热键（本会话桌面自动化不提供系统级键盘输入，只验证了注册与消息处理器）；副屏上用物理鼠标拖四角手柄；真实 LED 墙上的视觉几何读数；120 Hz 满帧与端到端 1–2 帧延迟计量；4K 200% 缩放布局（本机为 150% 缩放）；物理 HDMI 运行中热拔出与真双显卡跨卡捕获。这些不是“已验证”。

详见 [测试记录](docs/TESTING.md)、[架构设计](docs/ARCHITECTURE.md) 与 [VDD 桥接说明](docs/VDD.md)。

## 2. 环境、构建与全局工具链变更

### 已有环境（本次未替换或降级）

- Windows 11 x64（Build 26300）
- Rust stable **1.100.1**（`stable-x86_64-pc-windows-msvc`，rustc 3acc79c0 / rustup 默认工具链）
- Visual Studio 2022 Build Tools（MSVC x64 + Windows SDK **10.0.26100.0**）
- Git、PowerShell（`cl` 不在当前 PATH，但 Cargo 通过 MSVC 工具链正常链接）
- 显卡：NVIDIA GeForce RTX 5060 Laptop GPU（驱动 32.0.16.2147；Intel 核显在设备列表中但本次两屏均由 NVIDIA LUID `00000000:00014A61` 驱动）

### 本次额外全局安装（可复用，不在项目目录内）

| 名称 | 版本 / 方式 | 环境变量改动 |
| --- | --- | --- |
| `clippy`（`cargo-clippy`） | `rustup component add clippy` → stable 工具链组件 | 无；rustup shim 已在原 PATH |
| `rustfmt`（`cargo-fmt`） | `rustup component add rustfmt` → stable 工具链组件 | 无；rustup shim 已在原 PATH |
| `Virtual Display Driver (MttVDD)` | 用户授权后由本地已下载官方签名驱动包安装（版本 `26.12.3.103`，配置位于 `C:\VirtualDisplayDriver\`，设备实例 `ROOT\DISPLAY\0002`） | 无 |

未安装 Rust 工具链本体、MSVC、SDK、LLVM 或便携版构建工具；没有新增或修改系统 PATH；没有安装管理员常驻应用服务。Rust crate 依赖由 Cargo 下载到用户 Cargo 缓存并由 `Cargo.lock` 锁定。

### 构建

```powershell
cargo check --all-targets
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
# 输出主程序 target\release\displaystretch.exe

# 需要 Inno Setup 6。-Verify 会在 target 下解压并比对主程序和许可证的 SHA-256。
.\scripts\package.ps1 -Verify
# 安装包和 .sha256 校验文件位于 dist 目录
```

- Cargo 版本要求：Rust **≥ 1.85**（edition 2024 + `let ... else` / `is_none_or` 等用法）；实际验证 1.100.1。
- 运行时需要系统自带 `d3dcompiler_47.dll`（Windows 10/11 默认存在）用于首次启动的运行时 HLSL 编译。
- 0.1.0 历史 Release 产物：**5,699,072 字节 ≈ 5.44 MiB**（SHA-256 `8C0D3DF1A26744924FA7A6E01CCD1677FEDB4EF2019E04C2FEEC2BD0F70BDD67`；略超 3–5 MB 的“尽量”目标约 0.44 MiB，未为此牺牲可调试错误信息或功能）。

## 3. 运行与命令行

```powershell
target\release\displaystretch.exe                 # 托盘常驻，打开控制面板
target\release\displaystretch.exe --minimized     # 启动时只驻留托盘
target\release\displaystretch.exe --data-dir D:\DisplayStretchData
target\release\displaystretch.exe --diagnose --out displaystretch-diagnose.json
target\release\displaystretch.exe --smoke-calibration 1500 1
target\release\displaystretch.exe --version
```

- **数据目录**：默认 `%LOCALAPPDATA%\DisplayStretch`；`--data-dir` 或环境变量 `DISPLAYSTRETCH_DATA_DIR` 可覆盖。
  - `settings.json`：界面设置、最近选择目标（稳定身份：GDI 设备名 + LUID + target id，**不保存 HMONITOR**）、窗口选择、热键、主题、虚拟屏选项。
  - `profiles.json`：手动场地配置；不保存目标或窗口句柄。
  - `logs\displaystretch.log`：结构化本地文本日志（启动时轮转超过 4 MB 的旧日志为带时间戳文件，不删除）。
- **日志隐私**：只记录状态、显示器/窗口标题等技术信息，不记录任何捕获像素；本仓库不包含运行产生的带用户窗口标题的原始日志。
- `--diagnose`：输出显示器、活动适配器、HDR/白电平、窗口、WGC 支持、VDD 就绪状态 JSON；Release 是 GUI 子系统，建议加 `--out <文件>` 读取报告。
- `--smoke-calibration [ms] [index]`：真实 GPU 上创建输出窗口与交换链并绘制校准图形后自动退出，用于验收，不捕获桌面、不写像素。

### 权限模型

- 主程序及控制面板清单为 **`asInvoker` / `uiAccess=false`**（见 `assets/displaystretch.exe.manifest`），永不请求常驻管理员权限。
- 只有用户开始 A3/B 且 VDD 已就绪时，才通过 `ShellExecuteExW("runas")` 启动同 exe 的 `--vdd-helper apply ...` 子命令写 `C:\VirtualDisplayDriver\vdd_settings.xml`。
- 普通启动、A1/A2、校准、停止、退出均不弹 UAC。退出时关闭虚拟屏只走已开放的命名管道，不自动提权。

## 4. 界面与交互

- **固定操作栏**显示输出状态、源与目标、开始或停止输出、进入或完成校准。底栏显示实际注册的紧急热键和运行性能。可选的性能浮层可拖动，默认关闭。
- **标签页**分为输出控制、几何校准、场地配置、驱动与高级设置、事件日志。输出页展示双路实时捕获，几何校准页提供方向按钮和校准图样。
- **输出控制**显示双路 SDR 预览、设备选择、分辨率、刷新率、接口和色彩状态。A2 通过左侧下拉框选择窗口。展开显示器详细信息可查看坐标、适配器、LUID 和目标 ID。
- **几何校准**：左边距/右边距/上边距/下边距（滑块 + 数值，`0..0.45`，对边和上限 `0.90`）、参考框宽高比 `0.25..4.0`、旋转 0/90/180/270、重置全部几何；实时显示 `W_eff/H_eff`、`k`、`R_led`、当前模式虚拟分辨率与 B 模式取整残差；可选四点透视编辑器（TL/TR/BR/BL 的归一化 X/Y、吸附、有效性错误）；键盘微调参数选择。
- **场地配置**：命名、保存/覆盖、另存为新配置、应用、覆盖、删除（内联确认）、导入并合并不覆盖现有同名配置、导出全部。JSON 文件路径直接可编辑；不依赖网络或文件选择器组件。
- **驱动与高级设置**：采样滤镜（Bilinear / Bicubic Catmull-Rom / Lanczos3）、HDR 请求、性能浮层开关、A3 16:9 预设、B 自动/手动分辨率、刷新率、关闭虚拟屏选项、VDD 状态/探测/打开配置目录、主题（跟随系统/浅色/深色）、全局快捷键编辑/应用/恢复默认与注册状态。注册失败会保留原设置，可解决占用后点“重新注册”。
- **校准模式**（副屏仅显示 Shader 图形，无 egui 控件）：
  - 细网格、中心参考框、内切椭圆（在物理 LED 上应为圆）、中心十字；
  - 有效区四条边与全部关键图形的**黑色晕圈 + 白色/强调色核心**双色描边；
  - 启用透视时显示四边形边线与四个可拖动手柄（选中手柄为橙色）。
  - **键盘微调**（校准中且没有文本输入框聚焦）：`↑/↓` 选择参数，`←/→` 微调（按住 `Shift` 为精细步进），`Enter` 完成校准，`Esc` 退出校准。egui 控件本身支持 Tab 聚焦、方向键和 Enter。
- **遵循系统主题与字体**：`msyh.ttc` 等系统中文字体在面板创建时动态读取；关闭面板即丢弃 egui `Context`、字体字节、渲染器、交换链与 D3D11 设备，不常驻内存。
- **关闭面板**：`X` 仅销毁面板（首次关闭会保存），托盘仍在；只是托盘静默驻留时不再持有 egui/D3D11 资源。托盘左键打开面板，右键菜单提供打开/开始或停止/进入或退出校准/退出。

### 默认全局快捷键

| 动作 | 默认组合 |
| --- | --- |
| 紧急停止（隐藏输出窗口、停止捕获、释放交换链；故障/逃生时也尝试关闭 VDD 虚拟屏） | `Ctrl+Alt+Shift+Esc` |
| 启停输出 | `Ctrl+Alt+Shift+Space` |
| 切换模式 A/B | `Ctrl+Alt+Shift+M` |
| 进入校准 | `Ctrl+Alt+Shift+C` |

热键由独立看门狗线程注册；可在“驱动与高级设置”中修改，至少一个修饰键 + 普通按键。若新组合无效/重复/被系统占用，界面列出失败原因并保留上一组可用注册（尤其不会丢掉逃生热键）；若紧急停止热键注册失败会有红色显著警示。格式和解析边界见 `src/hotkey.rs` 的单元测试。

## 5. 模式与几何

| 模式 | 捕获源 | 输出映射 |
| --- | --- | --- |
| **A1 屏幕镜像** | 优先内置屏，可手动选择屏幕（WGC，含光标） | 按源比例适配 LED 有效区，保留必要的黑边 |
| **A2 指定窗口** | 用户点选的顶层窗口 `HWND`（WGC，含光标） | 同上；目标窗口最小化/关闭/不可见/捕获保护 → 立即停止并提示 |
| **A3 16:9 虚拟屏** | VDD 独立扩展屏，16:9（1080p/1440p/4K 预设） | 保留比例 + 黑边，适合 PPT 演讲者视图整体投射 |
| **B 宽幅虚拟屏满铺** | 按 LED 物理宽高比自动创建的 VDD 虚拟屏 | 整幅虚拟桌面挤压映射到有效区，吸收 8 像素取整残差 |
| **校准** | 无捕获；HLSL 程序化图形 | 直接写入目标屏交换链 |

关键公式（完整推导见 [架构设计](docs/ARCHITECTURE.md)）：

- 有效区 `w = 1-L-R`、`h = 1-T-B`，`W_eff = W_out·w`、`H_eff = H_out·h`；
- 参考框在光栅中的宽高比 `A_ref`，**横向拉伸系数 `k = 1/A_ref`**，物理 LED 宽高比 **`R_led = k·W_eff/H_eff`**；
- Fit 模式在“物理 LED 空间”用 `R_led` 适配源旋转后的比例，再在光栅中按 `1/k` 横向预压缩；有效区其余部分为黑；
- B 模式自动虚拟屏：`R_led ≥ 16:9` 时保留 1080 短边、长边 round8，否则保留 1920 长边、短边 round8；90°/270° 旋转按交换后的比例计算；超出 VDD 范围时按比例缩小并保持 8 像素对齐，仍不合法则给明确错误，绝不发送非法分辨率；
- 四点透视：`TL,TR,BR,BL` 归一化输出坐标 → 解 3×3 单应性矩阵 → Shader 中用逆矩阵逐像素透视图映射，仅采样 `q∈[0,1]²`。凹四边形、自交、重合/零面积和越界均被拒绝。

### 校准与取舍说明

- 边距是“LED 处理器可见/裁切后的有效区在 HDMI 输出光栅中的位置”，不是内容自身的黑边；内容在物理 LED 空间内按源比例适配居中。
- `A_ref` 控制的是中心参考框在光栅像素中的宽高比；在物理 LED 上把它调成正方形时得到正确的 `k`。默认 `A_ref=1.0` 即出厂假设 `k=1`。
- 四点透视启用时，四角点取代自动 Fit/Fill 内容框；无效四边形在引擎里只回退为无透视映射并警告，不会杀掉正在运行的输出。

## 6. HDR 与色彩管线

- **源**：WGC 优先请求 `R16G16B16A16_FLOAT` scRGB（Windows HD Color 开启时），否则回落 `B8G8R8A8_UNORM` sRGB。
- **目标**：仅当用户请求 HDR、目标 `hdr_supported` 且 `hdr_enabled`、FP16 交换链创建成功、`RGB_FULL_G10_NONE_P709`（scRGB G10）受支持并设置成功时才启用 HDR；任何失败回退 SDR，界面/日志给出具体原因。
- **输出 HDR**：HDR 源 scRGB 直通（FP16 线性）；SDR 源线性化后乘以 `SDR_white_nits/80`（scRGB 中 SDR 参考白的代码值）；校准参考线的白色同样按 `SDR_white_nits/80` 缩放，黑色保持 0。
- **输出 SDR 且源 HDR**：线性 `× 80/SDR_white_nits` 后 sRGB 编码并裁剪（简化回退，不是 HDR 直通）；源 SDR 则在线性光中做滤镜后重新编码。
- **SDR 白电平**按微软定义换算：`nits = raw/1000 × 80`（raw=1000 → 80 nits），再钳制到 40–1000 nits 供 Shader 使用。
- **采样**：Bilinear（4 点）、Catmull-Rom Bicubic（4×4）、Lanczos3（6×6），均在边界 clamp；`Texture2D.Load` + 解析权重，不依赖采样器；全部在 HLSL 中实现并在测试中由 FXC 编译。
- **延迟与拷贝**：捕获与输出共用同一个 D3D11 设备，WGC 帧的 SRV 直接交给像素着色器；没有 staging 纹理、没有 CPU 读回、没有中间全帧拷贝。每帧 Present 后立即释放 WGC 帧；输出交换链为 2 缓冲 `FLIP_DISCARD`、`Present(1,0)` 垂直同步。

## 7. 稳定性与异常处理

- 输出目标在运行中从拓扑消失 → 立即停止捕获、销毁全屏窗口、释放交换链、进入错误状态并说明“目标显示器已断开”；目标分辨率变化同样安全停止。
- A2 源窗口关闭、不可见、最小化、被 `GetWindowDisplayAffinity` 标记为捕获保护（`WDA_EXCLUDEFROMCAPTURE`/`WDA_MONITOR`）、标题与选择时不一致（句柄复用）→ 拒绝启动或立即停止并给出原因。
- WGC 错误 / 设备丢失 / Present 失败 / 无效几何参数 → 停止并释放，不崩溃；无效透视四边形可回退继续运行。
- 每帧重建捕获 SRV；WGC 窗口尺寸变化由捕获层重建帧池；`CreateFreeThreaded` 帧池 + 拉取最新帧。
- 2 秒没有收到捕获帧时提示“捕获尚未产生画面”（窗口遮挡、受保护内容等）；不把它误报为正常画面。
- 配置损坏/解析错误：内存回退默认并把警告显示在界面/日志；**加载过程不写磁盘**；首次后续保存前把损坏原文归档为 `*.invalid-<unix_ms>.json`，不丢失原文件。数值越界只在内存钳制并警告，原文件不动。
- VDD 未安装/UAC 取消/管道失败：明确错误、A1/A2 仍可用；A3/B 启动失败后回滚本次新启用的 VDD。逃生热键、故障、模式切换时也会尝试关闭虚拟屏；正常用户停止/退出遵守“停止/退出时禁用虚拟屏”选项。

## 8. VDD 虚拟显示器与安装

> **本机已安装并实测官方签名版 Virtual-Display-Driver `26.12.3.103`**（由用户授权从本地官方 Driver-Only 包安装，不随本仓库分发）：A3（`1920×1080@60`）、模式 B（`2592×1080@60`）、真实 UAC 提权 helper 写入与设备重启、用户态扩展附加与无残留分离均已实机跑通；PowerPoint 演讲者视图待实机配合 PowerPoint 验证。详细安装步骤、官方协议、helper 参数和驱动版本注意事项见 **[docs/VDD.md](docs/VDD.md)**。

概要：

1. 从 [VirtualDrivers/Virtual-Display-Driver 官方 Releases](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/latest) 安装已签名 x64 驱动（控制 App 的 “Download & install” 或 Driver-Only ZIP 的 README/Device Manager 步骤；安装需要管理员并可能要求重启/重新登录，按官方安装指引）。
2. 确认 `C:\VirtualDisplayDriver\vdd_settings.xml` 存在，且命名管道 `\\.\pipe\MTTVirtualDisplayPipe` 可达。DisplayStretch 的“驱动与高级设置 → 重新探测 VDD”只提供检测/入口，不会替你下载或静默安装驱动。
3. 在 DisplayStretch 中选择模式 A3 或 B，确认输出目标。
   - 若当前拓扑或已加载的 VDD 驱动已提供所需的精确分辨率/刷新率且 `vdd_settings.xml` 的 GPU 已匹配，DisplayStretch 直接通过用户态 `ChangeDisplaySettingsExW` 将 VDD 虚拟屏作为**独立扩展显示器**附加（永不使用复制模式），**无需弹 UAC**、秒级启动；
   - 若需要切换新分辨率（如模式 B 宽幅 `2592×1080`）或重新绑定 GPU，程序通过 `ShellExecuteExW("runas")` 启动提权 helper 原子写入受管 XML 段（`monitors.count=1`、`gpu.friendlyname`、单个 `<resolution>`），并优先通过 `Get-PnpDevice` + `pnputil /restart-device` 重启 `Root\MttVDD` 使驱动 cleanly 重载 XML，随后自动扩展附加虚拟屏并重试 WGC 启动（应对驱动重启后 DWM 短暂 `E_INVALIDARG` 窗口）。
4. 停止/退出/逃生热键时，若启用了“关闭输出时禁用虚拟屏”，程序优先通过用户态 `ChangeDisplaySettingsExW` 将 VDD 虚拟屏从 Windows 桌面分离（**实机验证 `vdd_remaining=0`，无幽灵副屏残留**，且避免触发上游 26.12.x 的 `RELOAD_DRIVER` UMDF 崩溃）。
5. 桥接层按官方当前上游实现；旧式 `DISPLAY_COUNT:n` 命令集是显式环境变量选择的兼容模式（`DISPLAYSTRETCH_VDD_PROTOCOL=legacy`），**未在官方驱动上验证**。

### 上游 VDD 26.12.3 实机验证发现与适配

在真实 VDD `26.12.3.103` 上实机测试并修复的关键行为差异（详见 [docs/VDD.md](docs/VDD.md)）：

- **`loadSettings()` 与 `RELOAD_DRIVER` 崩溃**：实机证实上游 `ReloadDriver(HANDLE hPipe)` 存在 UMDF 崩溃（多次触发后 `ROOT\DISPLAY\0002` 会进入 `CM_PROB_FAILED_POST_START`）或管道超时（25 s），且不重新读取 `<resolutions>`。因此上游模式下 `helper_apply` 写完 XML 后优先用 `pnputil /restart-device` 干净重启设备（同时可自动恢复异常状态的设备），不再盲目连发三次重载管道命令。
- **关闭虚拟屏与幽灵副屏**：上游 XML 加载器把 `<count>0</count>` 当作 1，`SETDISPLAYCOUNT 0` 不会移除显示器。DisplayStretch 改用用户态 `ChangeDisplaySettingsExW` 仅分离非主屏的 VDD 显示器（绝不触碰物理屏或第三方虚拟屏），实机确认停止后虚拟屏立即从桌面消失且 VDD 驱动保持健康在线。
- **IddCx 间接适配器 LUID 亲和性**：Windows IddCx 虚拟屏在 DXGI/DisplayConfig 中始终拥有独立的间接适配器 LUID（与物理 GPU LUID 不同），但 DXGI 会在 `adapter_name` 中上报绑定的实际渲染 GPU 描述（如 `NVIDIA GeForce RTX 5060 Laptop GPU`）。DisplayStretch 对虚拟屏按绑定的 `adapter_name` 判断同卡亲和性，绑定不同 GPU 时仍报跨卡警告。

## 9. 性能与资源实测（0.1.0）

以下为同一台笔记本、RTX 5060 Laptop GPU、2 个真实物理显示器（外接 4K HDR HDMI + 内置 3200×2000 165 Hz）上的实测；数据不是估算：

| 项目 | 实测 |
| --- | --- |
| Release 主程序体积 | **5,699,072 字节（5.44 MiB）** |
| Release 启动为 `--minimized` 仅托盘（空闲） | 工作集 **15.2 MB**，私有提交 2.5 MB，6 线程；5 秒内 CPU 时间 **0 ms**（系统采样分辨率下约 0%） |
| Release 关闭面板回到托盘后 | 工作集 **33.0 MB**，私有提交 12.1 MB（首次启动略高；仍在 15–35 MB 目标内） |
| Release 面板打开 | 工作集约 100 MB（含独立 SDR D3D11 设备、egui 与系统字体），关闭即释放 |
| Debug 关闭面板后对照 | 125.4 MB → **48.3 MB**（释放约 77 MB）；重新打开后约 120 MB |
| 校准输出（Release，内置 3200×2000@165 Hz，SDR） | 199 帧 / 1.23 s = **162.0 FPS**；单帧提交约 0.004 ms；退出码 0 |
| 校准输出（Release，外接 3840×2160@120 Hz，HDR scRGB FP16） | 146 帧 / 1.24 s = **117.7 FPS**；单帧提交约 0.028 ms；退出码 0 |
| 校准输出（Debug，165 Hz 同一目标） | 164.9–165.0 FPS |
| 模式 A3（真实 VDD 1920×1080@60 → 内置 3200×2000） | **64.7 FPS**，单帧提交 **0.018 ms**；SDR BGRA8，`single_gpu=true`，`zero_copy=true`；紧急停止后 0 幽灵副屏 |
| 模式 B（真实 VDD 2592×1080@60 → 内置 3200×2000） | **64.5 FPS**，单帧提交 **0.018 ms**；SDR BGRA8，`single_gpu=true`，`zero_copy=true`；紧急停止后 0 幽灵副屏 |
| A1（Debug，3840×2160 主屏 → 3200×2000 内置屏） | 面板运行约 **70–75 FPS**（捕获帧率与呈现帧率同步；单帧提交约 0.02 ms）；SDR BGRA8，单卡零拷贝 |
| A2（Debug，顶层 NVIDIA overlay 窗口 → 内置屏） | 正常运行；静态叠加窗口 2 FPS，未出现 WGC 错误 |
| WGC 真实监视器捕获（SDR BGRA8，3840×2160 → 3200×2000） | 3 s 捕获/呈现 107 帧；SRV 绑定全部成功 |
| WGC FP16 HDR 源 → SDR 输出 | 3840×2160 `R16G16B16A16_FLOAT`；123 帧 / 3 s 全部经 Shader 呈现；单卡零拷贝 |
| WGC FP16 HDR 源 → scRGB FP16 HDR 输出 | 外接 27GXC 3840×2160@120 HDR；`HDR scRGB · FP16 (G10 / P709)` 激活，无回退；132 帧 / 2 s（含自捕获）全部经 Shader 呈现 |
| 真实 GPU 校准交换链 | SDR 3200×2000 与 HDR scRGB 3840×2160 均成功；24 帧无设备丢失；强制在未开启 HDR 的内置屏请求 HDR → 回退 SDR 且原因 `目标显示器未开启 Windows HDR` |

> FPS 度量是“实际呈现帧数 / 时间”，取决于 WGC 是否产生新帧。主屏的桌面内容/控制面板刷新率、窗口内容是否变化会影响捕获帧率；A1 的 70–75 FPS 并不代表管线极限，更不是 120 Hz 验收。`PerfStats.frame_ms` 是提交耗时（常量上传 + draw call，不含 Present 垂直同步等待）。**未做 4K@120Hz 满帧或 1–2 帧端到端延迟的仪器化计量**。

## 10. 测试与验证

### 0.2.0 回归测试

- `cargo test --locked --all-targets` 覆盖独立桌面和复制路径的识别、内置屏优先、手动指定、目标重绑定、同屏拦截、屏幕断开与布局保护。
- `cargo test --locked --lib -- --ignored live_previews_receive_both_desktops_and_release_frames windows_accepts_saved_desktop_for_restore hardware_shader_corner_order --test-threads=1 --nocapture` 使用真实 GPU 验证两路 WGC 捕获、egui 离屏绘制、预览释放重建、方向和 Windows 原始显示配置有效性。显示配置只调用校验，不实际切换。
- 本机识别了内置屏 3200×2000、HDMI 主屏 3840×2160 和 VDD 1920×1080。默认选择前两块物理屏。未在正在工作的桌面上执行复制模式切换、热拔插和恢复操作。

### 0.1.1 回归测试

- `cargo test --locked --all-targets` 通过 102 项，另有 3 项依赖真实显卡或全局热键的库测试和 6 项桌面测试按需执行。
- `cargo test --locked --lib -- --ignored --test-threads=1` 测试真机像素方向、热键重载及冲突后的回退与重试。
- `cargo test --locked --test hardware_smoke -- --ignored calibration_overlay_renders_on_real_gpu wgc_monitor_capture_and_shader_binding_work_together --test-threads=1` 验证副屏校准和主屏采集绑定。该命令会短暂打开置顶窗口。
- 方向回归测试通过 D3D11 WARP 和硬件设备执行与输出窗口相同的着色器。测试仅读回人工合成的四色纹理和测试图，检查四个角度、三种滤镜、非对称边距、透视及方向文字。正常输出仍保留显存内的捕获路径。

### 0.1.0 原始验收记录

- `cargo test --all-targets`：**99 passed, 0 failed, 1 ignored**；被忽略的是真实全局热键注册测试，另有 6 个默认忽略的硬件冒烟（需要交互式桌面）。
- `cargo test --lib hotkey::tests::reload_releases_old_ids_and_registers_new_combinations -- --ignored --nocapture`：**1 passed**。该测试真实注册/注销四个系统级热键，验证“先注销旧 ID 再注册新组合”的回归修复；运行前需关闭正在运行的 DisplayStretch。
- `cargo test --test hardware_smoke -- --ignored --test-threads=1`：**6 项均已在真机上验证通过**（真实 GPU 校准层、真实拓扑、真实 WGC + SRV 绑定、A1 引擎退出后 WinRT MTA 回归、真实 VDD 模式 A3 1920×1080 端到端与零幽灵清理、真实 VDD 模式 B 2592×1080 宽幅端到端与零幽灵清理；注：A3 与 B 分别对应各自已写入 VDD 的目标分辨率）。
- `cargo clippy --all-targets -- -D warnings`：通过（0 告警）。
- `cargo fmt --all -- --check`：通过。
- `cargo build` 与 `cargo build --release`：均成功。
- 单元测试覆盖：几何/边距/k/R_led/旋转/Fit-Fill、round8 与模式 B 自动分辨率、单应性求解与病态输入、配置往返/缺字段/损坏归档/越界钳制/导入导出、热键解析/去重、显示拓扑分类与 join 规则、WGC 辅助规则、VDD XML 改写/管道传输/提权 helper 参数约束、HLSL 编译与常量缓冲区布局、UI 启动/切换逻辑、键盘微调步进等。

早期版本实机 UI 验证的关键操作（详见 [docs/TESTING.md](docs/TESTING.md)）：

1. 未选目标点击“开始输出” → 出现红色错误 toast，不启动任何窗口。
2. 手动选内置屏 → 映射更新；开始/校准要求二次确认；取消不改变状态。
3. 进入校准 → 副屏渲染（165 FPS）；方向键右 3 次将左边距变为 0.015、`W_eff` 变为 3152、`R_led` 变为 1.576；`Enter` 完成校准。
4. 开始 A1 → 真实 WGC 捕获主屏并在目标屏显示，状态运行中；向看门狗线程投递已注册的 `WM_HOTKEY`（id=1）后立即变为“已通过逃生热键停止输出”，资源释放。
5. A2 → 可选择模式并显示真实窗口列表；选择句柄后若窗口标题变化，启动被拒绝并显示具体原因；刷新并选择真实顶层窗口后 A2 启动成功。
6. 四点透视：界面使 TL.x=1.000 造成顶边重合 → 立即显示“存在重合或过短的边”及回退提示；“吸附到当前画面”恢复为有效四边形。
7. 保存配置 `Test Hall` → `profiles.json` 实际写入；“另存为”/“覆盖”/删除确认/导入导出由 UI 逻辑与文件函数覆盖。
8. 关闭面板：工作集下降，进程与托盘仍在；通过托盘命令重新打开，新 egui/D3D11 资源重新创建。
9. 面板内退出与托盘退出：保存设置/Profiles，销毁面板、移除托盘、停止引擎、退出看门狗线程并结束进程。

硬件/系统验证局限与未测试项已在上文明确列出，不在最终交付中声称为通过。

## 11. 已知问题与限制

1. **DRM/HDCP**：WGC 对受保护视频表面常只返回黑帧，不提供“这是受保护内容”的错误码。DisplayStretch 会检测窗口捕获保护标志、WGC Closed/错误、窗口最小化/关闭，并对 2 秒无帧发出提示；但无法在不读取 GPU 像素（CPU readback 会破坏零拷贝与隐私设计）的前提下，把“受保护黑帧”与“源内容本来全黑”100% 区分。界面/文档已说明这一限制。受保护内容本身也不保证可被合法捕获。
2. **VDD/虚拟屏**：见第 8 节与 docs/VDD.md；真实 VDD `26.12.3.103` 的 A3、模式 B、UAC helper 与无残留清理已实机通过，但 PowerPoint 演讲者视图、UAC 取消现场点击及旧式冒号协议（`DISPLAY_COUNT:n`）未实机验证。上游驱动本身的 `ReloadDriver(hPipe)` 缺陷已被本实现规避（优先用 `pnputil /restart-device` 与用户态扩展分离）。
3. **HDR**：已验证 scRGB 交换链、FP16 捕获、SDR↔HDR 格式转换与回退路径可运行；未做色彩仪测量、HDR 元数据（HDR10 static metadata）直通或 HDR→SDR 感知色调映射；HDR→SDR 是线性裁剪回退。WGC FP16 是否能捕获特定 HDR 桌面/受保护内容取决于系统与显卡驱动，失败时会回退/提示。
4. **实机输入**：本会话桌面自动化不提供系统级键盘输入；已验证热键成功注册和看门狗收到 `WM_HOTKEY` 消息后的完整处理，但未用物理键盘实际按下。副屏四角鼠标拖动未用物理鼠标实际点击；其引擎轮询/命中/归一化更新逻辑与校准层手柄由 GPU 测试/代码审阅覆盖。
5. **多屏高级验证**：未测试真实热拔出、目标模式切换中途恢复、4 屏以上、不同 DPI 混合（本机 150%）、4K 200% 缩放、120 Hz 输入满帧与 1–2 帧延迟仪器化、多个虚拟屏冲突、核显+独显跨卡捕获的现场行为。对应错误处理代码存在，但不等于通过现场验收。
6. **配置导入/导出**使用路径文本输入而非原生文件选择对话框；这是刻意的轻量实现（所有按钮均实际读写本地 JSON）。
7. **0.1.0 Release 体积** 5.44 MiB，略超 3–5 MB 的尽量目标；托盘常驻 15.2–33 MB 与空闲 CPU 0% 达标；控制面板打开时约 100 MB 属于按需 UI/D3D 资源，关闭即释放。
8. **代码签名** 0.2.0 的主程序和安装包均未签名。
9. 本程序无常驻管理员组件、网络代码、遥测、截图缓存、自动更新或自启动注册（本机按用户授权单独安装了开源签名 VDD 驱动）。

## 12. 未实现功能及原因

- **DXGI Desktop Duplication 回退捕获**、**自定义 3D LUT**：需求中列为后续可扩展方向，不属于当前 P0/P1/P2 必须功能，未实现；捕获接口与后处理已分离（`capture_wgc` 只交付 D3D11 纹理，`render_d3d11` 只消费 SRV + RenderPlan），便于后续接入。
- **以 CPU 读回像素来可靠识别 DRM/HDCP 黑帧**：未实现且有意避免——会违反“捕获画面只在显存中流转、绝不写盘/保持零拷贝”的约束。替代措施是窗口捕获保护检测、WGC 错误/关闭检测、无帧提示和文档说明。
- **完整 HDR→SDR 感知色调映射**：未实现；当前为确定性线性缩放+裁剪回退，避免引入不受控的第三方 tonemap 曲线。HDR 目标直通不受影响。
- **自动下载/安装 VDD 驱动**：未实现；驱动安装是需管理员/重启的系统级变更，本程序只提供桥接、诊断、提权 helper 与安装入口指引（README/docs、打开配置目录）。
- **未完成的实机验收**：PowerPoint 演讲者视图、UAC 取消现场点击、物理键盘热键、副屏鼠标拖动、真实 LED 墙校准读数、120 Hz/延迟计量、多屏热拔出、真双显卡跨卡捕获等（原因见上，需要相应硬件/软件/人工环境）。

## 13. 代码结构与开发辅助

- 业务/数学：`src/calibration.rs`、`src/model.rs`、`src/profile_store.rs`
- 引擎/线程：`src/engine.rs`、`src/hotkey.rs`、`src/logging.rs`、`src/main.rs`
- 平台层（unsafe 收口）：`src/platform/{display_topo,capture_wgc,render_d3d11,vdd_bridge,runtime}.rs`
- UI：`src/ui/{mod,panel,view,preview,logic,theme,tray}.rs`
- HLSL：`shaders/render.hlsl`（捕获反变形、旋转、滤镜、HDR/SDR 转换）、`shaders/calibration.hlsl`（无 egui 的程序化校准图形）
- 开发/验收辅助：`examples/hw_probe.rs`（拓扑/真实校准/真实 WGC 捕获验证）、`tests/hardware_smoke.rs`（默认 ignored 的硬件测试）
- 资源：`assets/displaystretch.exe.manifest`（asInvoker + PerMonitorV2）、`assets/displaystretch.ico`、`build.rs`、`Cargo.lock`
- 打包脚本位于 `scripts/package.ps1` 和 `scripts/installer.iss`

### 核对原始官方的参考

- [VirtualDrivers/Virtual-Display-Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)（源码/协议分析；没有把驱动二进制包含在本仓库）
- [DISPLAYCONFIG_SDR_WHITE_LEVEL](https://learn.microsoft.com/en-us/windows/win32/api/wingdi/ns-wingdi-displayconfig_sdr_white_level)（白电平单位定义）
- [Windows.Graphics.Capture 概述](https://learn.microsoft.com/en-us/windows/apps/develop/media-authoring-processing/screen-capture)

## 许可证

MIT（见 `Cargo.toml`；第三方 crate 遵循各自许可证）。本项目不包含或再分发 VDD 驱动、第三方中文字体或用户截图。
