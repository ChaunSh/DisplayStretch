# VDD 虚拟显示器桥接与安装说明

DisplayStretch 的 A3（16:9 标准虚拟屏）与 B（宽幅虚拟屏满铺）依赖开源 **Virtual-Display-Driver (VDD)** 提供独立虚拟显示器。本仓库**不分发、不静默安装** VDD 驱动。本机已按用户授权安装官方签名版 VDD **`26.12.3.103`**（`ROOT\DISPLAY\0002`），并已完成真实 UAC helper 写入/重启、模式 A3（`1920×1080@60`）与模式 B（`2592×1080@60`）端到端捕获输出及零幽灵副屏清理的实机验证。

## 1. 已验证与未验证

| 项目 | 状态 |
| --- | --- |
| XML 解析/受管段改写/保留无关注释/实体转义与回读校验 | 单元测试通过（官方 fixture + 边界 GPU 名） |
| 官方宽字符管道命令格式、UTF-16LE 无 NUL 传输、分块/超时/断开回读 | 用本地 mock pipe server 测试通过 |
| 提权参数解析、GPU 名称 hex 编码、结果文件限制、无提权时不写盘 | 单元测试通过 |
| 未安装 VDD 时 `probe()` 快速返回不可用、不弹 UAC | 本机真实运行通过（安装前 `--diagnose` 与 UI） |
| 已安装 VDD `26.12.3.103` 时 `probe()` 返回就绪（退出码 0） | 本机真实运行通过 |
| `--vdd-helper apply` 真实 UAC 写入 XML、备份并 `pnputil /restart-device` 重载 | 本机真实运行通过（`1920×1080@60` 与 `2592×1080@60` 均退出码 0） |
| A3（`1920×1080@60`）与模式 B（`2592×1080@60`）独立扩展虚拟屏 + WGC + HLSL + 同卡零拷贝 + 紧急停止无残留 | 本机真实运行通过（64.7 / 64.5 FPS，`single_gpu=true`，`vdd_remaining=0`） |
| PowerPoint 演讲者视图、UAC 对话框点击取消现场交互 | **未实机验证**（UAC 取消错误路径已有单元测试与错误文案处理） |
| 旧式 `DISPLAY_COUNT:n` 冒号兼容命令 | 仅有隔离的命令格式测试；上游官方驱动不识别，**未验证** |

## 2. 官方驱动安装（需要管理员，可能需重启/重新登录）

来源：[VirtualDrivers/Virtual-Display-Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)（基于 IddCx 1.11；截至 2026-12-17 当前发布线为 26.12.x / 25.7.23 等）。

1. 打开 [官方 Releases](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/latest)。**不要**从第三方转载站下载驱动。
2. 二选一：
   - **带控制 App 的便携版**：运行官方 `VirtualDriverControl`，在 Dashboard → “Display driver lifecycle” → “Download & install” 同意 UAC；驱动在线后可在 App 里设置虚拟屏数量/分辨率/GPU。
   - **Driver-Only ZIP**：解压后按官方 Wiki/README 的“Manual installation”步骤操作（安装签名证书/在设备管理器添加 `MttVDD` 根枚举设备）；具体以官方安装文档为准。
3. 安装完成后确认：
   - Windows 显示设置出现独立虚拟显示器（可设“扩展这些显示器”，不要把物理 LED 屏设为“复制”）。
   - 存在配置文件 `C:\VirtualDisplayDriver\vdd_settings.xml`。
   - 控制管道 `\\.\pipe\MTTVirtualDisplayPipe` 可达。
   - 设备管理器中的根枚举设备为 `Root\MttVDD`；驱动服务名通常为 `MttVDD`。
4. 在 DisplayStretch →“驱动与高级设置 → 重新探测 VDD”确认状态变为“VDD 已就绪/已安装 · 未响应”。若只是已安装未运行，先按官方方式启动/启用驱动。

> 仅安装/启用 VDD 后，DisplayStretch 才允许点选模式 A3/B。程序不会自动连接在线下载，也不会在启动时提权。

## 3. 实现使用的官方协议

参考官方 `master` 的 `Virtual Display Driver (HDR)/MttVDD/Driver.cpp` 与 `vdd_settings.xml`：

- **配置路径**：`C:\VirtualDisplayDriver\vdd_settings.xml`（UTF-8；按字节保留原格式、缩进、注释与无关节）。
- **命名管道**：`\\.\pipe\MTTVirtualDisplayPipe`，消息模式，双向。
- **命令编码**：UTF-16LE，`wchar_t` 命令缓冲上限 128 字符（去掉结尾 NUL 后实现按 **126 个 UTF-16 单元** 作为命令长度上限）；每条命令用**新连接**发送（驱动每个连接只 `ReadFile` 一次）。
- **官方命令**：
  - `PING`（回 `PONG`，有时被驱动丢弃）；
  - `SETGPU "<DXGI 适配器描述>"`（严格双引号；驱动按 GPU 描述绑定渲染适配器）；
  - `SETDISPLAYCOUNT <n>`（官方用这个而非 `DISPLAY_COUNT:n`）；
  - `RELOAD_DRIVER`（见下文崩溃 caveat）。
- **XML 受管节**：
  - `<monitors><count>1</count></monitors>`（关闭为 `0`）；
  - `<gpu><friendlyname>…</friendlyname></gpu>`（XML 实体转义，如 `&amp;`/`&lt;` 等）；
  - `<resolutions>` 只保留请求的一个 `<resolution>{width,height,refresh_rate}`，旧的自定义列表由受管段替换，避免 32/100 模式上限下堆积冗余项；
  - 其他元素/注释/缩进/全局刷新率全部保留；重复的受管节只保留第一个；缺失的受管节在 `<vdd_settings>` 结束前插入。
- **默认开启策略（上游 VDD `26.12.x`）**：
  1. 若拓扑中已有精确匹配分辨率、兼容刷新率（±1.5 Hz）与目标 GPU 名称的活动 VDD 虚拟屏，直接复用，不弹 UAC；
  2. 若驱动已提供精确模式且 `vdd_settings.xml` 的 `<gpu><friendlyname>` 已匹配，但显示器当前处于分离状态，直接用用户态 `ChangeDisplaySettingsExW` 将其扩展附加到现有显示器右侧（永不复制），不弹 UAC；
  3. 需要新分辨率（如模式 B 宽幅）或切换 GPU 时，才调用提权 helper 写 XML（先备份 → 原子替换 → 回读校验）并优先通过 `Get-PnpDevice` + `pnputil /restart-device` 重启 `Root\MttVDD` 干净加载新 XML（仅在重启失败或 `legacy` 协议下回退管道重载命令），随后自动扩展附加并做最长 20 s 的 WGC 启动重试。
- **写配置**：先备份（带时间戳的原文件副本）→ 同目录临时文件 + 原子替换 → 回填校验。配置未变化时不重写、不产生无意义备份。失败时不报告成功。
- **GPU 同卡（IddCx 间接适配器实机行为）**：VDD 只接受 DXGI 描述字符串而不是 LUID。Windows IddCx 虚拟屏在 DisplayConfig/DXGI 中总有独立的间接适配器 LUID（与物理 GPU LUID 不同），但 DXGI 会在 `DisplayInfo.adapter_name` 中上报绑定的渲染 GPU 描述（如 `NVIDIA GeForce RTX 5060 Laptop GPU`）。DisplayStretch 将目标屏的 `adapter_name` 写入 XML，并在运行时对虚拟屏比对 `adapter_name` 确认是否同卡；若绑到不同 GPU，界面标记“跨显卡 / 非零拷贝”、`snapshot.single_gpu=false` 并记录包含双方显卡名与 LUID 的告警。

### 3.1 退出/切换虚拟屏

- 正常停止、退出、逃生热键、故障或切换模式需要关闭虚拟屏时，DisplayStretch 优先调用用户态 `ChangeDisplaySettingsExW` 仅分离非主屏的 VDD 虚拟屏（绝不触碰物理屏或 Parsec/GameViewer 等第三方虚拟屏）。实机验证可彻底移除幽灵副屏（`vdd_remaining=0`），且**无需 UAC**、不会触发上游 `RELOAD_DRIVER` 导致 UMDF 驱动崩溃。
- 仅在用户态分离失败或显式指定 `DISPLAYSTRETCH_VDD_PROTOCOL=legacy` 时，才回退发送命名管道关闭命令（`SETDISPLAYCOUNT 0` / `DISPLAY_COUNT:0` + `RELOAD_DRIVER`）。
- 直接以管理员运行 `displaystretch.exe --vdd-helper disable --vdd-protocol upstream` 可手动执行 helper 版 XML/管道关闭。

### 3.2 上游 VDD 实机验证结论（26.12.3.103）

以下结论均已在本机真实 VDD `26.12.3.103` 上实机复现并针对性加固：

1. `loadSettings()` 只在 WDF `EvtDeviceAdd` 调用；管道命令不会重新加载 `<resolutions>`。因此在提权 helper 中优先执行 `pnputil /restart-device <InstanceId>`，实机确认 `1920×1080` ↔ `2592×1080` 均可可靠生效，并可自动恢复处于 `CM_PROB_FAILED_POST_START` 的 VDD 设备。
2. 实机证实连续通过管道向 `26.12.3.103` 发送 `SETGPU` / `SETDISPLAYCOUNT` / `RELOAD_DRIVER` 会触发驱动超时（25 s）及 `WUDFHost.exe` UMDF 崩溃，多次崩溃后系统会将 `ROOT\DISPLAY\0002` 置为 `CM_PROB_FAILED_POST_START`。本实现现已在上游默认路径规避热管道重载崩溃（改由 `pnputil /restart-device` 与用户态扩展分离完成），实机反复启停后 `probe` 始终返回退出码 0。
3. 上游 XML 加载器把 `<count>0</count>` 当作 1，`SETDISPLAYCOUNT 0` 不会移除显示器；本实现通过用户态 `ChangeDisplaySettingsExW` 分离解决了幽灵副屏问题。
4. 驱动重启后虚拟屏会比 DWM/WGC 可捕获时机早几秒出现在拓扑中（`CreateForMonitor` 临时返回 `E_INVALIDARG`）；引擎仅对 VDD 源做最长 20 秒的 `HMONITOR` 重解析与 WGC 启动重试。
5. 旧式冒号命令 `DISPLAY_COUNT:0/1` 不是上游官方协议。设置环境变量 `DISPLAYSTRETCH_VDD_PROTOCOL=legacy`（或 `colon`）可启用兼容路径，**未在真实旧驱动上验证**。
6. 32/100 模式上限：桥接层只写一个目标分辨率，去重并替换 `<resolutions>` 受管段，避免堆积冗余项。A3 必须是 16:9 且 1280×720–7680×4320；B 自动/手动均按宽 640–7680、高 360–4320、8 的倍数、总像素 ≤7680×4320 校验。

## 4. 提权 helper

主程序用 `ShellExecuteExW`、verb `runas` 启动**同一可执行文件**，不依赖单独安装的常驻服务或计划任务；父进程等待有超时并读取 helper 的结果文件（路径在 `%TEMP%` 且限制为规定的前缀/后缀，UTF-8 hex 传递，防参数注入）。GPU 名以 UTF-8 字节 hex 传递，helper 再校验合法性。

直接调试用法：

```powershell
# 只读探测，不需要提权
target\release\displaystretch.exe --vdd-helper probe

# 需要管理员令牌（UAC）；参数必须全部有效
target\release\displaystretch.exe --vdd-helper apply --vdd-width 3840 --vdd-height 1080 --vdd-refresh 60 --vdd-gpu-hex <UTF8-GPU-NAME-HEX> --vdd-protocol upstream

# 同样需要管理员令牌
target\release\displaystretch.exe --vdd-helper disable --vdd-protocol upstream
```

- `apply`/`disable` 在非管理员令牌下立即返回 `HELPER_EXIT_NOT_ELEVATED`，**不写任何文件**。
- 也可以传 `--vdd-result-hex <hex(临时结果文件路径)>` 让 helper 把详细中文结果写入文件，供提权父进程读取。
- `--vdd-protocol` 支持 `upstream` / `legacy` / `auto`；环境变量 `DISPLAYSTRETCH_VDD_PROTOCOL` 同样可设置（显式参数优先）。

### 退出码

| 常量 | 值 | 含义 |
| --- | --- | --- |
| `HELPER_EXIT_OK` | 0 | 成功 |
| `HELPER_EXIT_FAILED` | 1 | 通用失败（含未预期错误） |
| `HELPER_EXIT_INVALID_ARGS` | 2 | 参数错误/校验失败（不写盘） |
| `HELPER_EXIT_NOT_ELEVATED` | 3 | helper 未以管理员运行（不写盘） |
| `HELPER_EXIT_CONFIG` | 4 | XML 读取/校验/写入失败 |
| `HELPER_EXIT_PIPE` | 5 | 命名管道不可达/命令失败（`apply` 在写 XML 前先 PING，不可达时不改文件） |
| `HELPER_EXIT_NOT_READY` | 6 | helper `probe` 报告 VDD 未就绪 |

提权取消会在父进程以“用户取消了 UAC 提权”类错误返回；主程序不崩溃，A3/B 不启动，A1/A2 仍可用。错误/回退提示会显示在控制面板顶部/事件日志。

## 5. 现场排查清单

1. `displaystretch.exe --diagnose --out diag.json`：看 `vdd.installed / pipe_reachable / config_present / ready / probe_error`。
2. 管道/配置路径是否与 `C:\VirtualDisplayDriver\vdd_settings.xml`、`\\.\pipe\MTTVirtualDisplayPipe` 一致（不同 VDD 分支可能不同，本桥接针对官方上游）。
3. 安装/重启 VDD 后，“重新探测 VDD”；显示拓扑应出现新的 `DeviceKind::Virtual`（VDD 为 `is_vdd=true`，Parsec/Oculus/GameViewer 等不算 VDD）。
4. 检查 helper 输出或 `%TEMP%\displaystretch-vdd-*.txt` 结果文件；查看 Windows 事件查看器 / VDD 驱动日志中 `WdfObjectGet_IndirectDeviceContextWrapper` 或设备重启失败。
5. A3/B 开始后看 `EngineSnapshot.vdd`、`virtual_display`、`gpu_affinity_note`：期望虚拟屏实际分辨率等于请求值；若 LUID 不同，需在 VDD/Windows 图形设置中把 VDD 绑定到与 HDMI 目标相同的 GPU。
6. 仍无法移除虚拟屏：Windows 显示设置 → 高级显示 / 设备管理器禁用 `Root\MttVDD`，或用官方 Control App 管理数量。不要通过删除系统驱动文件等方式“清理”。
