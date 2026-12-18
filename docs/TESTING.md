# DisplayStretch 测试记录

测试日期：2026-12-17（Asia/Shanghai）；机器：Windows 11 x64 Build 26300，Rust 1.100.1，RTX 5060 Laptop GPU，2 个物理显示输出：

| 枚举索引 | 设备 | 分辨率 / 刷新率 | 桌面位置 | 类型 | 色彩 |
| --- | --- | --- | --- | --- | --- |
| 0 | `\\.\DISPLAY2`（无友好名，回退 GDI 名） | 3200×2000 @ 164.995 Hz | (-3200, 948) | Internal / DisplayPort embedded | HDR 支持但未开启；8 bpc；SDR 白 80 nits |
| 1 | **27GXC** `\\.\DISPLAY1` | 3840×2160 @ 120.000 Hz | (0, 0) | External / HDMI，**Windows 主屏** | HDR 支持且开启；12 bpc；SDR 白 80 nits |

两者同属 NVIDIA GeForce RTX 5060 Laptop GPU。初轮测试时未安装 VDD（验证了无 VDD 降级与非管理员保护）；随后按用户授权在本机安装了官方已签名 VDD **`26.12.3.103`**（`ROOT\DISPLAY\0002`，管道 `\\.\pipe\MTTVirtualDisplayPipe`，配置 `C:\VirtualDisplayDriver\vdd_settings.xml`），完成 A3/B 实机闭环与回归复测。WGC 支持为 true。

本文件只记录技术与验收信息；原始界面验证日志含桌面窗口标题，不随源码发布。

## 1. 自动测试

执行与结果：

```text
cargo fmt --all -- --check                          -> exit 0
cargo clippy --all-targets -- -D warnings          -> Finished，0 warnings（-D warnings）
cargo test --all-targets                           -> lib: 99 passed, 0 failed, 1 ignored；integration: 0 run, 6 ignored；其他 target 0 tests
cargo test --lib hotkey::tests::reload_releases_old_ids_and_registers_new_combinations -- --ignored --nocapture
                                                   -> 1 passed（真实注册/注销系统热键；需先关闭 DisplayStretch）
cargo test --test hardware_smoke -- --ignored --nocapture --test-threads=1
                                                   -> 6 项硬件冒烟全部在真机通过（1920×1080 配置下 5 项全绿含 A3；2592×1080 配置下 5 项全绿含模式 B）
cargo build                                        -> Finished debug
cargo build --release                              -> Finished release
```

证据文件：

- [unit-tests.txt](evidence/unit-tests.txt)：全部 target 的 `cargo test --all-targets` 输出（99 passed）
- [hardware-smoke.txt](evidence/hardware-smoke.txt)：最新 5 项硬件冒烟通过输出（含模式 B 2592×1080 与 WinRT MTA 回归）
- [vdd-live-a3-b.txt](evidence/vdd-live-a3-b.txt)：真实 VDD 26.12.3.103 上 UAC helper 应用 + 模式 A3 (`1920×1080@60`) 与模式 B (`2592×1080@60`) 端到端实机验证记录
- [hotkey-reload-regression.txt](evidence/hotkey-reload-regression.txt)：真实全局热键“重新加载释放旧 ID”回归测试通过输出
- [clippy.txt](evidence/clippy.txt)：`cargo clippy --all-targets -- -D warnings`
- [release-build.txt](evidence/release-build.txt)：Release 构建输出

### 单元测试覆盖范围（99 项）

- `engine`：IddCx 间接适配器 LUID 与渲染显卡名同卡亲和性判断（同卡放行 / 异卡告警 / 物理屏仍按 LUID 判定）；已有活动 VDD 虚拟屏精确复用匹配规则（分辨率/刷新率容差/GPU 匹配/拒绝 Parsec 等非 VDD）；按模式输出正确的启动源日志标签。

- `calibration`：默认恒等映射；边距/参考宽高比/NaN 钳制；`k=2` 横向预压缩与 `R_led`；4:3 源的 pillarbox；90°/270° 旋转交换宽高比并居中；Margins 偏移；模式 B 满铺；`round8`；B 自动分辨率宽/窄/旋转/极限缩小；A3 与手动虚拟分辨率拒绝规则；单应性四角映射/往返/仿射中心/投影中心/退化/自交/凹四边形/越界/非有限；透视生成计划；四种旋转角点的逆采样公式。
- `profile_store`：设置全字段往返；缺字段默认值与警告；损坏 JSON 回退且不写原文件；数值越界仅在内存钳制；损坏文件后续保存前归档；Profiles CRUD/大小写重名覆盖/非法名；损坏 Profiles 归档；导出导入合并追加后缀且不覆盖（坏导入不改 store）；Profiles 不含易变目标/HWND 字段。
- `hotkey`：默认逃生热键解析；大小写/顺序归一化；F 键/数字/Win/Escape；错误与重复/缺修饰键拒绝；ID 唯一。
- `display_topo`：HDMI/DP/USB 分类；虚拟技术识别；VDD 名称/路径规则；内部/嵌入式；刷新率有理数；LUID 高低字拼装；GDI 与 DisplayConfig 按名/几何/唯一剩余配对；不重复使用 monitor；系统窗口类过滤；HDR 位与 SDR 白电平单位；旋转映射。
- `capture_wgc`：像素格式属性/映射；尺寸非负钳制；Target 句柄保持；空帧错误判定。
- `render_d3d11`：FXC 真实编译 `VSMain`、`PSRender`、`PSCalibration`；`RenderConstants=112`、`CalibrationConstants=176` 的 HLSL 对齐布局断言。
- `vdd_bridge`：协议命令生成（官方宽字符与旧式冒号隔离）；边界 GPU 名/UTF-16 单元/缓冲区；XML 受管段改写与无关节/注释保留；实体转义与回读（包括 `&`、`<`、`>`、引号、撇号）；count=0 只改 monitors；配置损坏报错不写盘；备份+原子写+回读校验；mock pipe PING 往返、无回复仍可达、UTF-16LE 无 NUL 透传、超时/缺失/过长命令；helper 参数（hex GPU、结果路径限制、无提权不写盘、退出码）；registry 辅助/时间格式等。
- `ui::logic`：未选目标阻止启动；外部物理目标不需确认；主屏/虚拟目标需确认且无外接物理屏 guidance；目标悬空错误；A2 无窗口/最小化/关闭错误；VDD 未就绪时 A3/B 阻断而 A1/A2 可用；校准只检查目标+确认；切换模式重新校验；键盘微调步进/Shift 精细/边距和上限/参考宽高比钳制；参数循环；映射文本；校准状态判定；Profile 不含目标/窗口。
- `ui`（mod）：默认导出路径在 Documents；`wide()` NUL 结束。

## 2. 真实硬件冒烟（显式执行）

### 2.1 `tests/hardware_smoke.rs`（6 项，均已实机通过；见 `hardware-smoke.txt` 与 `vdd-live-a3-b.txt`）

```text
calibration_overlay_renders_on_real_gpu ... ok
  → 在内置屏（3200×2000）创建真实 WS_POPUP/置顶交换链，含透视四边形的校准 Shader 渲染 3 帧；last_submit_ms≈0.012–0.024；device_removed=false
diagnose_topology_snapshot ... ok
  → 2 屏物理拓扑与 LUID/HDR/白电平一致
engine_a1_then_main_thread_wgc_survives_mta_lifecycle ... ok
  → 真实引擎线程运行 A1 并紧急停止/退出线程后，主线程立刻启动 WGC 捕获与 SRV 创建无 0xC0000005 崩溃
vdd_a3_engine_end_to_end_when_vdd_present ... ok
  → 真实 VDD 1920×1080@60 扩展附加 → WGC 捕获 → 3200×2000 渲染（64.7 FPS，submit_ms=0.018，single_gpu=true，zero_copy=true）→ EmergencyStop 后 0 幽灵副屏，VDD 管道保持就绪
vdd_b_ultrawide_engine_end_to_end ... ok
  → k=1.5 自动计算 2592×1080（8 像素对齐）→ 真实 VDD 2592×1080@60 扩展附加 → WGC 捕获 → 3200×2000 满铺渲染（64.5 FPS，submit_ms=0.018，single_gpu=true，zero_copy=true）→ EmergencyStop 后 0 幽灵副屏，VDD 管道保持就绪
wgc_monitor_capture_and_shader_binding_work_together ... ok
  → 同一 D3D11 设备上真实 WGC 捕获主屏 3840×2160（Bgra8Unorm），连续 3 帧都成功创建 SRV；未关闭
```

### 2.2 `examples/hw_probe.rs`

```powershell
cargo run --example hw_probe -- topology
cargo run --example hw_probe -- calibration 0 24   # 内置屏，SDR
cargo run --example hw_probe -- calibration 1 24   # 27GXC HDR 主屏
$env:DS_SMOKE_FORCE_HDR='1'; cargo run --example hw_probe -- calibration 0 4  # 强制在未开 HDR 的内置屏请求 HDR
cargo run --example hw_probe -- capture 0 3         # 捕获主屏 → 内置屏 SDR 输出，BGRA8 源
cargo run --example hw_probe -- capture 0 3         # 源为 HDR 开，prefer_hdr=true → FP16 捕获 → SDR 输出
cargo run --example hw_probe -- capture 1 2         # 目标 HDR 主屏 + prefer_hdr=true → FP16 捕获 → FP16 scRGB 输出（自捕获）
```

实测输出摘要（证据见 `docs/evidence/hw-probe-*.txt`）：

| 用例 | 结果 |
| --- | --- |
| `calibration 0 24` | 目标 `\\.\DISPLAY2` 3200×2000；`SDR · R8G8B8A8 UNORM`，hdr=false，24 帧 / 0.42 s，`last_submit_ms=0.0202`，`device_removed=false` |
| `calibration 1 24` | 目标 27GXC 3840×2160；**`HDR scRGB · FP16 (G10 / P709)`**，hdr=true，无 fallback，24 帧 / 0.40 s，`last_submit_ms=0.0262` |
| 强制 HDR on 内置屏 `calibration 0 4` | 回退 `SDR · R8G8B8A8 UNORM`，hdr=false，fallback=`Some("目标显示器未开启 Windows HDR")`；无错误 |
| `capture 0 3`（SDR 源） | 主屏 WGC `Bgra8Unorm` 3840×2160 content=3840×2160；107 帧捕获且 107 帧 SRV+Shader 呈现；capture_closed=false |
| `capture 0 3`（HDR 源码路径） | 主屏 WGC **`Rgba16Float`** 3840×2160，`prefer_hdr=true`；123 帧全部呈现到 SDR 目标；capture_is_hdr=true |
| `capture 1 2`（HDR 源 + HDR 目标） | WGC `Rgba16Float` 3840×2160；目标输出 `HDR scRGB · FP16 (G10 / P709)`，output_hdr=true，fallback=None；132 帧全部呈现；无错误 |

### 2.3 Release 构建与烟测

- 最终 Release 构建体积、哈希与烟测记录见 `docs/evidence/release-*.txt`（由最终构建命令生成；若磁盘上的构建产物晚于代码修改，请以对应证据文件为准）。
- Release `--diagnose --out`：`display_count=2`, `wgc_capture_supported=true`, `vdd.ready=true`, `vdd.installed=true`, `vdd.pipe_reachable=true`（虚拟屏在空闲时已干净分离，无幽灵副屏）。
- Release `--smoke-calibration 1200 0`：实际创建 3200×2000 SDR 输出并绘制校准层，`frames=199 elapsed=1.23s fps=162.0 last_submit_ms=0.004`，退出码 0；目标为 165 Hz 面板，162.0 FPS 为约 98% 刷新周期。
- Release `--smoke-calibration 1200 1`：外接 27GXC 3840×2160@120 Hz，**`HDR scRGB · FP16 (G10 / P709)`**，`frames=146 elapsed=1.24s fps=117.7 last_submit_ms=0.028`，退出码 0，无回退。
- 证据：[release-smoke-calibration-sdr.txt](evidence/release-smoke-calibration-sdr.txt)、[release-smoke-calibration-hdr.txt](evidence/release-smoke-calibration-hdr.txt)、[release-artifact.txt](evidence/release-artifact.txt)、[release-diagnose-summary.json](evidence/release-diagnose-summary.json)、[vdd-live-a3-b.txt](evidence/vdd-live-a3-b.txt)。

### 2.4 VDD helper 无驱动 / 非提权实测（最终 Release）

```powershell
target\release\displaystretch.exe --vdd-helper probe
# -> exit code 6；stderr: installed=false, pipe_reachable=false, config_present=false,
#    display_present=false, detail=未检测到 Virtual Display Driver (MttVDD) 驱动或控制管道…

target\release\displaystretch.exe --vdd-helper apply --vdd-width 3840 --vdd-height 2160 --vdd-refresh 60 --vdd-gpu-hex <UTF8("NVIDIA GeForce RTX 5060 Laptop GPU")> --vdd-protocol upstream
# 非管理员 shell：exit code 3；stderr: VDD 提权助手未以管理员身份运行（需要 UAC 提升后的令牌），未修改任何内容。
# 检查 C:\VirtualDisplayDriver\vdd_settings.xml 仍不存在；未启动 UAC helper 全链路。
```

证据：[vdd-helper-probe.stderr.txt](evidence/vdd-helper-probe.stderr.txt)、[vdd-helper-apply-no-driver.stderr.txt](evidence/vdd-helper-apply-no-driver.stderr.txt)（stdout 均为空）。这验证了无 VDD 时的只读探测与未提权不写盘的保护，不代表真实提权 apply/disable 已通过。

## 3. 内存 / CPU / 体积实测（Release，最终构建前一次采样；最终产物值见 evidence）

| 状态 | Working Set | Private bytes | 备注 |
| --- | --- | --- | --- |
| `--minimized` 启动，仅托盘 + 引擎 + 热键看门狗（空闲；最终构建复测） | **15.2 MB** | 2.5 MB | 6 线程；5 s 内进程 CPU 时间 0 ms（采样分辨率下 0%） |
| 打开控制面板（从托盘命令打开） | ≈99.8–100.3 MB | 105.6 MB | 含独立 SDR D3D11 设备 + egui + 已加载 msyh 字体；预期按需 |
| 关闭控制面板回到托盘后 | **33.0 MB** | 12.1 MB | 字体/egui/交换链/设备释放；仍在 15–35 MB 静默目标内 |
| Debug 关闭面板对照 | 125.4 → 48.3 MB | — | 随后从托盘重新打开恢复到 120.4 MB；再次开关同理 |
| Release 可执行文件 | — | — | **5,699,072 bytes = 5.44 MiB**；SHA-256 `8C0D3DF1A26744924FA7A6E01CCD1677FEDB4EF2019E04C2FEEC2BD0F70BDD67`（最终构建，见 evidence） |

说明：早先 fresh tray 15.3 MB，关闭过面板后 tray 33.0 MB（进程堆保留导致较高，但仍达标）；面板打开约 100 MB，这是按需 UI 内存，不是静默常驻占用。

## 4. 实机 UI 验证记录

用桌面窗口自动化对 Debug 构建（真实窗口、真实鼠标消息、真实键盘字符/方向键/Enter）操作，并用日志、配置文件和内存读数交叉核对。Release 具备相同 UI 代码；Release 窗口级自动化需要重新授权，未重复整套点击，但 Release 的启动、命令开关、smoke 与内存已单独实测。

| # | 操作 | 观察 / 结果 |
| --- | --- | --- |
| 1 | 未选目标点“开始输出” | 顶部出现红色 toast：`无法开始输出：尚未选择输出目标…`；未创建输出窗口、无 WGC 日志；进程继续 |
| 2 | 在目标列表点选 #1 内置屏 | 单选项/卡片高亮；映射显示 `主屏 → \\.\DISPLAY2`；出现风险提示与确认要求 |
| 3 | 点“进入校准” | 弹出模态“确认在此目标上进入校准？”；取消则保持空闲（无输出日志） |
| 4 | 确认进入校准 | 顶部“校准中 · 观察 LED 墙并调整几何参数”；165.0 FPS，单帧提交约 0.01 ms，阴影校准图形路径；无捕获；`ActiveSession` 输出窗口实际创建 |
| 5 | 校准中按 → 三次，再 Enter | 左边距从 0.000 → **0.015**；`W_eff 3152.0 px × H_eff 2000.0 px`、`k=1.0000`、`R_led=1.5760`；Enter 后停止校准回到空闲，输出/交换链释放 |
| 6 | 开始 A1：确认启动 | 状态“运行中 · 主屏 3840×2160（\\.\DISPLAY1）→ \\.\DISPLAY2 … 3200×2000 @ 165 Hz”；SDR BGRA8；FPS 与捕获 FPS 同步；单卡零拷贝；WGC 日志 B8G8R8A8_UNORM、3840×2160；约 70–75 FPS（Debug，静态/自刷新桌面） |
| 7 | 向热键看门狗线程投递已注册的 `WM_HOTKEY` id=1（模拟系统热键分发） | 日志“emergency hotkey pressed — hiding output window and stopping engine”；窗口立即隐藏；WGC 停止；状态“已通过逃生热键停止输出…”，大小归零；进程仍响应；UI 不崩溃。**不是物理键盘按下** |
| 8 | 关闭控制面板（WM_CLOSE），检查进程/内存 | 进程仍在、无主窗口；Debug WS 125.4→48.3 MB；Release 100.3→33.0 MB；日志“控制面板 D3D11 设备/交换链/Renderer/egui 上下文已释放”等 |
| 9 | 向托盘窗口投递 WM_COMMAND `TRAY_ID_OPEN` | 再次创建面板（新 HWND）并重新加载字体/创建独立 D3D11 设备；Debug WS 48.3→120.4 MB；Release 33.0→100.3 MB |
| 10 | A2 模式：点击 A2，选择窗口，启动 | 点击 A2 后进入“指定窗口”，显示窗口列表（含最小化条目）；选 `NVIDIA GeForce Overlay DT` 后启动，WGC 窗口捕获成功，状态运行中、SDR、单卡零拷贝、2.0 FPS（静态叠加窗口），随后停止成功 |
| 11 | A2 错误：启动时句柄标题变为另一窗口 | 拒绝启动；红色错误面板“源窗口已变化 — 句柄当前对应标题为 … 与选择时保存的 … 不一致…”；不崩溃，可刷新重试 |
| 12 | 四点透视：勾选启用，输入 TL.x=1.000 使顶边与 TR 重合 | 立即变红：“四点透视参数无效：存在重合或过短的边”；顶部 toast 说明输出已临时回退无透视映射；点“吸附到当前画面”恢复 0.000/1.000/1.000/0.000 与有效提示 |
| 13 | 保存场地配置 `Test Hall` | toast “已保存配置 ‘Test Hall’（同名配置已覆盖）”；`profiles.json` 中实际存在 1 个配置；`settings.json` 在退出时保存 `left=0.015, perspective=true, mode=window, selected_profile="Test Hall"` 等 |
| 14 | 托盘退出（程序化 WM_COMMAND `TRAY_ID_EXIT`）与面板“退出应用”确认 | 两者均退出进程；日志依次出现设置保存、面板资源释放、UI 清理、引擎停止、看门狗退出、应用退出；托盘图标移除 |
| 15 | 热键状态 | 界面列出 4 个已注册快捷键（紧急、启停、模式切换、进入校准）；无 failures；默认逃生热键已注册 |
| 16 | 关闭面板后重新打开再由 CUA 鼠标操作 | 最终构建中“点按位置钉住”修复后工作；修复前 CUA 合成点击在同一帧带尾随指针复位会被 egui 丢弃，真实鼠标不受影响；修复同时提高真实快速点击的健壮性 |
| 17 | 修改“启停输出”为 `Ctrl+Alt+Shift+F10` 并点击“应用快捷键” | 首次扩展验证发现真实缺陷：热键重载前未 `UnregisterHotKey`，导致全部热键报“已注册”；修复后界面提示成功，注册状态列表显示 F10，日志 `global hotkey set reloaded`，无 failures |
| 18 | 点击“恢复默认快捷键” | Toast 提示已恢复并提交后台重注册；注册列表恢复 `Ctrl+Alt+Shift+Esc / Space / M / C`，日志再次出现 `global hotkey set reloaded`；最终 `settings.json` 热键恢复默认 |
| 19 | Profile 行点击“应用”（当前为 A2，保存的 Test Hall 为 A1） | 模式切回 A1、映射变回“主屏 → 内置屏”，状态变为“与当前一致”，Toast“已应用配置 ‘Test Hall’”；随后保存的状态 `mode=mirror_primary, selected_profile=Test Hall, left=0.0` |
| 20 | 主题下拉选择“深色” | 整个面板即时切换为深色配色并保持可读（真实渲染截图核对）；再选择“跟随系统”恢复浅色 |
| 21 | 采样滤镜下拉选择 Lanczos3，再恢复 Bicubic | 下拉显示三个真实滤镜选项；选择后设置写入共享状态、Profile 行变“已修改 · 未保存”；恢复 Bicubic 后回到“与当前一致” |
| 22 | 切换“请求 HDR”勾选，再取消 | 勾选后 Profile 变“已修改 · 未保存”，字段提示目标未开启 HDR 将回退 SDR；取消后恢复“与当前一致”；最终 `hdr_enabled=false` |
| 23 | 导出全部 → 导入并合并 → 删除导入项 | 导出实际写入 `target/round2-profiles.json`（1 个配置）；导入后界面出现 `Test Hall (导入 1)`（保留原 `Test Hall`）；点击“删除”出现内联确认，确认后列表移除并显示“已删除配置 … (导入 1)”，最终 `profiles.json` 只保留 1 个 Test Hall |

> 上表第 7 项仅验证了“热键线程收到已注册 `WM_HOTKEY` 消息后的完整处理”，并不等于物理按键验收。由于本会话 `cua.getCapabilities().systemInput=false`，无法用系统级输入发送物理键盘组合；记录时明确区分。

### 4.1 扩展验证发现并修复的缺陷（第 2 轮）

- **缺陷**：`hotkey.rs` 的 `WM_APP_RELOAD_HOTKEYS` 分支在注册新热键前没有注销旧的 ID。Windows 的 `RegisterHotKey` 对同一线程 ID 会报 `ERROR_HOTKEY_ALREADY_REGISTERED (0x80070581)`，即使用户只改了其中一个组合。结果自定义快捷键永远无法生效，回滚逻辑保留了旧组合并向界面显示三条“已注册”失败。
- **修复**：在注册新组合前调用 `unregister_range()`；若新组合失败，再次注销已部分注册的新 ID 并重新注册上一组可用组合。失败时旧组合继续有效；成功时日志 `global hotkey set reloaded`。
- **回归测试**：新增 `hotkey::tests::reload_releases_old_ids_and_registers_new_combinations`（默认 `#[ignore]`，因为它会真实注册四个系统级热键，需先停止正在运行的 DisplayStretch）。本机单独运行通过（1 passed）：初始 F6–F9 → 改为 F10 → 非法重复组合被拒绝并保留 F10 → 恢复初始 F6–F9。
- **界面复测**：修复后应用 F10 成功、恢复默认成功；最终保存为默认热键。扩展验证的 17–23 行均通过。

### 4.2 真实 VDD 26.12.3.103 实机验证发现并修复的缺陷（第 3 轮）

1. **WinRT MTA 销毁导致后续 WGC 调用崩溃（`0xC0000005`）**：引擎线程调用 `RoInitialize(RO_INIT_MULTITHREADED)` 并填充 `windows-core` 静态 `FactoryCache`，线程退出后 Windows 卸载 MTA，导致后续主线程 WGC 调用解引用失效工厂指针崩溃。修复：在 `capture_wgc.rs` 引入 `Once` 保护的 `CoIncrementMTAUsage()` 保持进程级隐式 MTA 存活，并新增 `engine_a1_then_main_thread_wgc_survives_mta_lifecycle` 真机回归测试验证通过。
2. **上游 VDD 26.12.3 `RELOAD_DRIVER` 导致管道超时与 `WUDFHost.exe` 崩溃**：实机确认连续发 `SETGPU`/`SETDISPLAYCOUNT`/`RELOAD_DRIVER` 会触发 25 s 管道超时并多次导致 UMDF 崩溃，最终令 `ROOT\DISPLAY\0002` 进入 `CM_PROB_FAILED_POST_START`，且 `<count>0</count>` 不会移除幽灵副屏。修复：`helper_apply` 上游模式写完 XML 后优先用 `pnputil /restart-device` 干净重载；启动时复用/用户态扩展附加（`ChangeDisplaySettingsExW`），停止/退出时优先用户态分离 VDD 虚拟屏（实机验证 `vdd_remaining=0` 且 VDD 保持健康在线）。
3. **VDD 重启后 DWM/WGC 短暂拒绝捕获（`E_INVALIDARG`）**：新增仅针对 VDD 源的最长 20 s `HMONITOR` 重解析与 WGC 启动重试。
4. **IddCx 间接适配器 LUID 误报跨显卡警告**：IddCx 虚拟屏 LUID 独立于物理 GPU，但 `adapter_name` 报告绑定的渲染 GPU。修复：`engine.rs` 对虚拟屏按 `adapter_name` 判断同卡亲和性，并补充单元测试。
5. **A3/B 启动日志打印过期 A2 窗口名**：`engine.rs` 启动日志改为按 `OutputMode` 生成准确源描述，并补充单元测试。

## 5. 验收进度与剩余需现场验收清单

- [x] 安装官方 VDD 后 `--vdd-helper probe` 返回 ready（退出码 0）；界面“VDD 已就绪”。
- [x] A3：扩展附加 16:9（`1920×1080@60`）虚拟扩展屏，WGC 捕获该屏并经 HLSL 输出至目标物理屏，`single_gpu=true / zero_copy=true`，紧急停止后 0 幽灵副屏残留。
- [x] B：按 `R_led`（`k=1.5`）自动计算 8 像素对齐宽幅分辨率 `2592×1080@60`，提权写入并重启 VDD，WGC 捕获满铺输出，`single_gpu=true / zero_copy=true`，紧急停止后 0 幽灵副屏残留。
- [x] 真实 UAC 允许：helper 原子写 XML、备份、经 `pnputil /restart-device` 重载成功（退出码 0），并验证非管理员直接调用拒绝写盘（退出码 3）。
- [x] 实机确认官方 VDD `26.12.3.103` 的重载与移除语义并规避 `RELOAD_DRIVER` 崩溃，记录驱动版本与恢复机制。
- [ ] PowerPoint 演讲者视图实际显示在虚拟屏的现场兼容性验证。
- [ ] 真实 UAC 弹窗点击“取消”的交互验证（代码错误处理与降级已有逻辑与测试覆盖）。
- [ ] 物理键入 `Ctrl+Alt+Shift+Esc`（以及启停/模式切换/进入校准、自定义热键），包括在输出窗口全屏、面板未打开时。
- [ ] 在副屏校准层用物理鼠标拖动四个角点手柄（以及对边距/参考框/旋转/滤镜的实时观察）。
- [ ] 运行中物理拔掉目标 HDMI（或安全禁用显示适配器输出）→ 立即停止并恢复桌面；重新连接后重新选择。
- [ ] A2 目标窗口最小化/关闭/设为捕获保护/播放典型 DRM 内容 → 明确错误/提示；确认黑帧限制符合现场预期。
- [ ] 真实 LED 墙上按参考框/内切圆校准 `k`，确认物理比例正确；记录校准读数。
- [ ] 双显卡（Intel 核显 + NVIDIA 独显）下捕获源/目标/VDD 的跨卡警告与实际性能。
- [ ] 4K@120Hz 满帧、单帧延迟 1–2 帧的仪器化测量；4K 200% 及 1080p 150% 布局目检。
- [ ] 多个 VDD 虚拟屏共存 / VDD Control App 同时管理时“退出时关闭虚拟屏”的安全性。
