//! Shared, plain-data types used by the UI, engine and platform layers.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::calibration::{
    A3_PRESETS, Calibration, GeometryError, Rotation, auto_mode_b_resolution,
    validate_custom_virtual_resolution, validate_mode_a3_resolution,
};

pub const APP_NAME: &str = "DisplayStretch";
pub const SETTINGS_SCHEMA_VERSION: u32 = 1;
pub const LOG_RING_CAPACITY: usize = 160;

// ---------------------------------------------------------------------------
// Output modes and phases
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    /// A1: mirror a physical screen. Keep the serialized mode name for old profiles.
    #[default]
    MirrorPrimary,
    /// A2: capture a single selected top-level window.
    Window,
    /// A3: capture a standard 16:9 VDD virtual display.
    VirtualStandard,
    /// B: capture a wide VDD virtual display and fill the whole LED wall.
    VirtualWide,
}

impl OutputMode {
    pub const ALL: [OutputMode; 4] = [
        OutputMode::MirrorPrimary,
        OutputMode::Window,
        OutputMode::VirtualStandard,
        OutputMode::VirtualWide,
    ];

    pub const fn code(self) -> &'static str {
        match self {
            OutputMode::MirrorPrimary => "A1",
            OutputMode::Window => "A2",
            OutputMode::VirtualStandard => "A3",
            OutputMode::VirtualWide => "B",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            OutputMode::MirrorPrimary => "A1 · 屏幕镜像",
            OutputMode::Window => "A2 · 指定窗口",
            OutputMode::VirtualStandard => "A3 · 16:9 虚拟屏",
            OutputMode::VirtualWide => "B · 宽幅虚拟屏满铺",
        }
    }

    pub const fn help(self) -> &'static str {
        match self {
            OutputMode::MirrorPrimary => {
                "优先捕获笔记本内置屏，也可自行选屏。开始输出时自动切换到扩展桌面。"
            }
            OutputMode::Window => {
                "只捕获一个指定窗口（含硬件光标），最小化、关闭或受保护窗口会明确报错。"
            }
            OutputMode::VirtualStandard => {
                "创建一个 16:9 虚拟扩展屏，适合把 PPT 演讲者视图整体放到独立副屏。"
            }
            OutputMode::VirtualWide => {
                "创建与 LED 物理比例一致的宽幅虚拟屏，满铺有效区并吸收 8 像素取整残差。"
            }
        }
    }

    pub const fn needs_vdd(self) -> bool {
        matches!(self, OutputMode::VirtualStandard | OutputMode::VirtualWide)
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|mode| mode.code().eq_ignore_ascii_case(code))
    }
}

impl fmt::Display for OutputMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// The engine can either show a warped capture or the procedural calibration
/// layer. Calibration is a transient mode and is never stored as a profile's
/// default deployment mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveMode {
    Output(OutputMode),
    Calibration,
}

impl ActiveMode {
    pub const fn code(self) -> &'static str {
        match self {
            ActiveMode::Output(mode) => mode.code(),
            ActiveMode::Calibration => "CAL",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            ActiveMode::Output(mode) => mode.label(),
            ActiveMode::Calibration => "校准 · 几何参考图形",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EnginePhase {
    #[default]
    Idle,
    Starting,
    Running,
    Calibrating,
    Stopping,
    Error,
}

impl EnginePhase {
    pub const fn label(self) -> &'static str {
        match self {
            EnginePhase::Idle => "空闲",
            EnginePhase::Starting => "正在启动",
            EnginePhase::Running => "正在输出",
            EnginePhase::Calibrating => "校准中",
            EnginePhase::Stopping => "正在停止",
            EnginePhase::Error => "已停止 · 需处理",
        }
    }

    pub const fn is_active(self) -> bool {
        matches!(
            self,
            EnginePhase::Starting
                | EnginePhase::Running
                | EnginePhase::Calibrating
                | EnginePhase::Stopping
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SamplingFilter {
    Bilinear,
    #[default]
    Bicubic,
    Lanczos,
}

impl SamplingFilter {
    pub const ALL: [SamplingFilter; 3] = [
        SamplingFilter::Bilinear,
        SamplingFilter::Bicubic,
        SamplingFilter::Lanczos,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            SamplingFilter::Bilinear => "Bilinear · 双线性（最快）",
            SamplingFilter::Bicubic => "Bicubic · Catmull-Rom",
            SamplingFilter::Lanczos => "Lanczos · Lanczos3（最锐）",
        }
    }

    pub const fn shader_value(self) -> u32 {
        match self {
            SamplingFilter::Bilinear => 0,
            SamplingFilter::Bicubic => 1,
            SamplingFilter::Lanczos => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    pub const ALL: [ThemePreference; 3] = [
        ThemePreference::System,
        ThemePreference::Light,
        ThemePreference::Dark,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            ThemePreference::System => "跟随系统",
            ThemePreference::Light => "浅色",
            ThemePreference::Dark => "深色",
        }
    }
}

// ---------------------------------------------------------------------------
// Monitors, display identity, sources
// ---------------------------------------------------------------------------

/// Stable display identity. Never persist an `HMONITOR` value: Windows reuses
/// those handles across topology changes. GDI device name + adapter LUID +
/// target id survive a re-enumeration of the same connected display.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct MonitorKey {
    pub gdi_device: String,
    pub adapter_luid: u64,
    pub target_id: u32,
}

impl MonitorKey {
    /// Windows can reassign GDI names when a cloned output becomes independent.
    pub fn same_connector(&self, other: &Self) -> bool {
        self == other
            || (self.adapter_luid != 0
                && self.adapter_luid == other.adapter_luid
                && self.target_id == other.target_id)
    }

    pub fn is_valid(&self) -> bool {
        !self.gdi_device.is_empty()
    }

    /// Human-readable LUID in the usual `HIGH:LOW` hexadecimal form.
    pub fn luid_text(&self) -> String {
        format!(
            "{:08X}:{:08X}",
            (self.adapter_luid >> 32) as u32,
            self.adapter_luid as u32
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Internal,
    External,
    Virtual,
    #[default]
    Unknown,
}

impl DeviceKind {
    pub const fn label(self) -> &'static str {
        match self {
            DeviceKind::Internal => "内置屏",
            DeviceKind::External => "外接物理屏",
            DeviceKind::Virtual => "虚拟显示器",
            DeviceKind::Unknown => "未分类显示器",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayInfo {
    pub key: MonitorKey,
    pub friendly_name: String,
    pub adapter_name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: f64,
    pub rotation_deg: u32,
    pub is_primary: bool,
    pub device_kind: DeviceKind,
    pub is_vdd: bool,
    pub output_technology: String,
    pub hdr_supported: bool,
    pub hdr_enabled: bool,
    pub bits_per_color: u32,
    pub sdr_white_nits: f32,
}

impl DisplayInfo {
    /// Connected targets without an independent GDI desktop have no dimensions yet.
    pub fn has_desktop(&self) -> bool {
        self.width > 0 && self.height > 0
    }

    /// A target that is unambiguously an external physical HDMI/DP/etc. panel.
    /// Anything else requires the second confirmation before output starts.
    pub fn is_external_physical(&self) -> bool {
        self.device_kind == DeviceKind::External && !self.is_vdd
    }

    pub fn size_text(&self) -> String {
        if !self.has_desktop() {
            return "待扩展".into();
        }
        format!(
            "{} × {} @ {:.2} Hz",
            self.width, self.height, self.refresh_hz
        )
    }

    pub fn position_text(&self) -> String {
        format!("({}, {})", self.x, self.y)
    }

    pub fn needs_confirmation(&self) -> bool {
        self.is_primary || !self.is_external_physical()
    }

    pub fn confirmation_reason(&self) -> String {
        if self.is_primary {
            "所选目标是 Windows 主屏。全屏输出会覆盖此屏幕。".into()
        } else if self.is_vdd || self.device_kind == DeviceKind::Virtual {
            "这是虚拟显示器。输出到虚拟屏可能造成循环捕获，或无法在实体屏上看到画面。".into()
        } else if self.device_kind == DeviceKind::Internal {
            "这是内置屏。开始后画面会全屏覆盖此屏幕，请确认目标选择正确。".into()
        } else {
            "无法确认该显示器的类型，请核对屏幕编号后再开始。".into()
        }
    }

    pub fn short_name(&self) -> &str {
        let name = self.friendly_name.trim();
        if name.is_empty() || name == self.key.gdi_device {
            self.key
                .gdi_device
                .strip_prefix(r"\\.\")
                .unwrap_or(&self.key.gdi_device)
        } else {
            name
        }
    }

    pub fn display_title(&self) -> String {
        format!(
            "{} · {} · {}",
            self.short_name(),
            self.size_text(),
            self.device_kind.label()
        )
    }
}

/// Capture source persisted by the app. A window is identified by HWND *and*
/// its title at selection time; the engine re-validates both before capture.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceChoice {
    #[default]
    PrimaryMonitor,
    Window {
        hwnd: i64,
        title: String,
    },
}

impl SourceChoice {
    pub fn window(&self) -> Option<(i64, &str)> {
        match self {
            SourceChoice::Window { hwnd, title } => Some((*hwnd, title.as_str())),
            SourceChoice::PrimaryMonitor => None,
        }
    }

    pub fn label(&self) -> String {
        match self {
            SourceChoice::PrimaryMonitor => "主屏（Windows 主显示器）".into(),
            SourceChoice::Window { title, .. } => {
                if title.trim().is_empty() {
                    "指定窗口（无标题）".into()
                } else {
                    format!("窗口 · {title}")
                }
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureWindowInfo {
    pub hwnd: i64,
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub minimized: bool,
}

impl CaptureWindowInfo {
    pub fn label(&self) -> String {
        let title = if self.title.trim().is_empty() {
            "（无标题窗口）"
        } else {
            &self.title
        };
        if self.minimized {
            format!("{title} · 已最小化 · {}×{}", self.width, self.height)
        } else {
            format!("{title} · {}×{}", self.width, self.height)
        }
    }
}

// ---------------------------------------------------------------------------
// Settings and profiles
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct VirtualDisplayPrefs {
    /// Mode A3 is always a standard 16:9 VDD mode.
    pub a3_width: u32,
    pub a3_height: u32,
    /// Mode B: auto-compute from R_led and 8-pixel alignment when true.
    pub b_auto: bool,
    pub b_width: u32,
    pub b_height: u32,
    pub refresh_hz: u32,
    /// Keep the saved preference key. Park the PnP adapter between sessions.
    pub disable_on_exit: bool,
}

impl Default for VirtualDisplayPrefs {
    fn default() -> Self {
        Self {
            a3_width: 1920,
            a3_height: 1080,
            b_auto: true,
            b_width: 1920,
            b_height: 1080,
            refresh_hz: 60,
            disable_on_exit: true,
        }
    }
}

impl VirtualDisplayPrefs {
    pub fn sanitize(&mut self) {
        if validate_mode_a3_resolution(self.a3_width, self.a3_height).is_err() {
            self.a3_width = 1920;
            self.a3_height = 1080;
        }
        if validate_custom_virtual_resolution(self.b_width, self.b_height).is_err() {
            self.b_width = 1920;
            self.b_height = 1080;
        }
        self.refresh_hz = self.refresh_hz.clamp(30, 240);
    }

    pub fn a3_label(&self) -> String {
        A3_PRESETS
            .iter()
            .find(|(w, h, _)| *w == self.a3_width && *h == self.a3_height)
            .map(|(_, _, label)| (*label).to_string())
            .unwrap_or_else(|| format!("{} × {}", self.a3_width, self.a3_height))
    }

    /// Effective VDD resolution for the chosen mode. Mode A3 uses its fixed
    /// 16:9 setting. Mode B uses manual values when `b_auto` is false, or the
    /// aspect-derived, 8-pixel-aligned resolution when it is true.
    pub fn resolution_for(
        &self,
        mode: OutputMode,
        calibration: &Calibration,
        output_width: u32,
        output_height: u32,
        rotation: Rotation,
    ) -> Result<(u32, u32), GeometryError> {
        match mode {
            OutputMode::VirtualStandard => {
                validate_mode_a3_resolution(self.a3_width, self.a3_height)?;
                Ok((self.a3_width, self.a3_height))
            }
            OutputMode::VirtualWide => {
                if self.b_auto {
                    let mut cal = calibration.clone();
                    cal.rotation = rotation;
                    auto_mode_b_resolution(&cal, output_width, output_height)
                } else {
                    validate_custom_virtual_resolution(self.b_width, self.b_height)?;
                    Ok((self.b_width, self.b_height))
                }
            }
            _ => Err(GeometryError::InvalidVirtualResolution(
                "该模式不使用虚拟显示器".into(),
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeySettings {
    /// Always-active escape hatch. Default: Ctrl+Alt+Shift+Esc.
    pub emergency: String,
    pub toggle_output: String,
    pub toggle_mode_ab: String,
    pub enter_calibration: String,
}

impl Default for HotkeySettings {
    fn default() -> Self {
        Self {
            emergency: "Ctrl+Alt+Shift+Esc".into(),
            toggle_output: "Ctrl+Alt+Shift+Space".into(),
            toggle_mode_ab: "Ctrl+Alt+Shift+M".into(),
            enter_calibration: "Ctrl+Alt+Shift+C".into(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppSettings {
    pub schema_version: u32,
    pub calibration: Calibration,
    pub mode: OutputMode,
    pub capture_filter: SamplingFilter,
    pub hdr_enabled: bool,
    pub virtual_display: VirtualDisplayPrefs,
    pub theme: ThemePreference,
    /// None follows the only eligible external display.
    pub target: Option<MonitorKey>,
    /// A1 override. None follows the embedded panel, then the physical primary.
    pub mirror_source: Option<MonitorKey>,
    pub preview_paused: bool,
    pub source: SourceChoice,
    pub selected_profile: Option<String>,
    pub hotkeys: HotkeySettings,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            calibration: Calibration::default(),
            mode: OutputMode::MirrorPrimary,
            capture_filter: SamplingFilter::Bicubic,
            hdr_enabled: false,
            virtual_display: VirtualDisplayPrefs::default(),
            theme: ThemePreference::System,
            target: None,
            mirror_source: None,
            preview_paused: false,
            source: SourceChoice::PrimaryMonitor,
            selected_profile: None,
            hotkeys: HotkeySettings::default(),
        }
    }
}

impl AppSettings {
    pub fn mirror_display<'a>(&self, displays: &'a [DisplayInfo]) -> Option<&'a DisplayInfo> {
        if let Some(key) = &self.mirror_source {
            return displays
                .iter()
                .find(|d| d.key.same_connector(key) && !d.is_vdd);
        }
        displays
            .iter()
            .filter(|d| d.device_kind == DeviceKind::Internal && !d.is_vdd)
            .max_by_key(|d| (d.has_desktop(), d.is_primary))
            .or_else(|| {
                displays
                    .iter()
                    .find(|d| d.is_primary && !d.is_vdd && d.device_kind != DeviceKind::Virtual)
            })
            .or_else(|| {
                displays
                    .iter()
                    .find(|d| d.is_external_physical() && d.has_desktop())
            })
    }

    pub fn output_display<'a>(&self, displays: &'a [DisplayInfo]) -> Option<&'a DisplayInfo> {
        if let Some(key) = &self.target {
            return displays.iter().find(|d| d.key.same_connector(key));
        }
        let source = (self.mode == OutputMode::MirrorPrimary)
            .then(|| self.mirror_display(displays))
            .flatten();
        let mut eligible = displays.iter().filter(|d| {
            d.is_external_physical() && !source.is_some_and(|s| s.key.same_connector(&d.key))
        });
        let first = eligible.next()?;
        eligible.next().is_none().then_some(first)
    }

    pub fn sanitize(&mut self) {
        self.schema_version = SETTINGS_SCHEMA_VERSION;
        self.calibration.sanitize();
        self.virtual_display.sanitize();
        // Empty or malformed persisted hotkeys fall back to their defaults at
        // parse time in the hotkey layer; keep the strings bounded here.
        for (value, default) in [
            (
                &mut self.hotkeys.emergency,
                HotkeySettings::default().emergency,
            ),
            (
                &mut self.hotkeys.toggle_output,
                HotkeySettings::default().toggle_output,
            ),
            (
                &mut self.hotkeys.toggle_mode_ab,
                HotkeySettings::default().toggle_mode_ab,
            ),
            (
                &mut self.hotkeys.enter_calibration,
                HotkeySettings::default().enter_calibration,
            ),
        ] {
            if value.trim().is_empty() || value.len() > 80 {
                *value = default;
            }
        }
        if self.mode.needs_vdd() && !self.hdr_enabled {
            // No change: HDR can always be requested; the engine decides if the
            // target supports it. This branch only documents the invariant.
        }
    }
}

/// A manually managed venue profile. Profiles never store a target monitor,
/// a window handle or any other volatile topology/session identity.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Profile {
    pub name: String,
    pub calibration: Calibration,
    pub default_mode: OutputMode,
    pub capture_filter: SamplingFilter,
    pub hdr_enabled: bool,
    pub virtual_display: VirtualDisplayPrefs,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            name: String::new(),
            calibration: Calibration::default(),
            default_mode: OutputMode::MirrorPrimary,
            capture_filter: SamplingFilter::Bicubic,
            hdr_enabled: false,
            virtual_display: VirtualDisplayPrefs::default(),
        }
    }
}

impl Profile {
    pub fn from_settings(name: impl Into<String>, settings: &AppSettings) -> Self {
        Self {
            name: name.into(),
            calibration: settings.calibration.clone(),
            default_mode: settings.mode,
            capture_filter: settings.capture_filter,
            hdr_enabled: settings.hdr_enabled,
            virtual_display: settings.virtual_display.clone(),
        }
    }

    pub fn apply_to(&self, settings: &mut AppSettings) {
        settings.calibration = self.calibration.clone();
        settings.calibration.sanitize();
        settings.mode = self.default_mode;
        settings.capture_filter = self.capture_filter;
        settings.hdr_enabled = self.hdr_enabled;
        settings.virtual_display = self.virtual_display.clone();
        settings.virtual_display.sanitize();
    }

    pub fn sanitize(&mut self) {
        self.calibration.sanitize();
        self.virtual_display.sanitize();
        self.name = self.name.trim().chars().take(64).collect();
    }

    /// Whether the geometry-bearing part of a profile matches current settings.
    pub fn matches_settings(&self, settings: &AppSettings) -> bool {
        self.calibration == settings.calibration
            && self.default_mode == settings.mode
            && self.capture_filter == settings.capture_filter
            && self.hdr_enabled == settings.hdr_enabled
            && self.virtual_display == settings.virtual_display
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileFile {
    pub schema_version: u32,
    pub exported_by: String,
    pub profiles: Vec<Profile>,
}

impl Default for ProfileFile {
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            exported_by: APP_NAME.into(),
            profiles: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Engine snapshot, commands, logs and VDD status
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    pub elapsed_ms: u64,
    pub level: LogLevel,
    pub message: String,
}

impl LogEntry {
    pub fn clock_text(&self) -> String {
        let total = self.elapsed_ms / 1000;
        format!(
            "{:02}:{:02}:{:02}",
            total / 3600,
            (total / 60) % 60,
            total % 60
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub const fn label(self) -> &'static str {
        match self {
            LogLevel::Info => "信息",
            LogLevel::Warn => "警告",
            LogLevel::Error => "错误",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PerfStats {
    pub fps: f32,
    pub frame_ms: f32,
    /// WGC frame arrival rate (may be lower than output FPS when the source
    /// is static or idle). Kept separate from the present FPS.
    pub capture_fps: f32,
    pub frames_presented: u64,
    pub capture_frames: u64,
    pub present_failures: u64,
    pub sample_window_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VddStatus {
    pub installed: bool,
    /// A bound, disabled MttVDD adapter has no pipe until we enable it.
    pub standby: bool,
    pub can_install: bool,
    pub pipe_reachable: bool,
    pub config_present: bool,
    pub config_path: String,
    pub pipe_name: String,
    pub detail: String,
    /// A VDD display is currently present in the enumerated topology.
    pub display_present: bool,
    pub probe_error: Option<String>,
}

impl VddStatus {
    pub fn ready(&self) -> bool {
        self.installed && self.pipe_reachable && self.config_present && self.probe_error.is_none()
    }

    pub fn can_start(&self) -> bool {
        self.ready()
            || (self.installed && self.standby && self.config_present && self.probe_error.is_none())
    }

    pub fn short_label(&self) -> &'static str {
        if self.can_start() && self.standby {
            "VDD 待机 · 可启用"
        } else if self.ready() {
            "VDD 已就绪"
        } else if self.installed {
            "VDD 已安装 · 不可用"
        } else if self.probe_error.is_some() {
            "VDD 不可用"
        } else {
            "未检测到 VDD"
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VirtualDisplayRuntime {
    pub active: bool,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub adapter_name: String,
    pub same_adapter_as_target: bool,
    pub virtual_monitor: Option<MonitorKey>,
}

#[derive(Clone, Debug, Default)]
pub struct EngineSnapshot {
    pub phase: EnginePhase,
    pub active_mode: Option<ActiveMode>,
    pub active_target: Option<MonitorKey>,
    pub active_source: Option<MonitorKey>,
    pub extended_by_app: bool,
    pub desktop_notice: Option<String>,
    pub active_target_name: String,
    pub source_summary: String,
    pub output_size: Option<[u32; 2]>,
    pub capture_size: Option<[u32; 2]>,
    pub color_space: String,
    pub hdr_requested: bool,
    pub hdr_active: bool,
    pub color_fallback_reason: Option<String>,
    pub perf: PerfStats,
    /// True when capture and presentation use the same D3D11 device and the
    /// captured texture is sampled directly by the shader (no CPU staging copy).
    pub zero_copy: bool,
    pub single_gpu: bool,
    pub gpu_affinity_note: Option<String>,
    pub status_headline: String,
    pub status_detail: String,
    pub last_error: Option<String>,
    pub logs: Vec<LogEntry>,
    pub next_log_seq: u64,
    pub displays: Vec<DisplayInfo>,
    pub displays_refreshed_unix_ms: u64,
    pub windows: Vec<CaptureWindowInfo>,
    pub vdd: VddStatus,
    pub vdd_busy: bool,
    pub vdd_feedback: Option<String>,
    pub virtual_display: VirtualDisplayRuntime,
    /// True while the escape hatch has hidden/released an output session.
    pub emergency_triggered: bool,
}

impl EngineSnapshot {
    pub fn set_logs_from(&mut self, logs: &std::collections::VecDeque<LogEntry>) {
        self.logs = logs.iter().cloned().collect();
    }

    pub fn status_text(&self) -> String {
        if self.status_headline.is_empty() {
            self.phase.label().to_string()
        } else {
            self.status_headline.clone()
        }
    }
}

/// Commands sent to the single engine thread. All structural changes go
/// through this channel; live calibration parameters are shared separately.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineCommand {
    RefreshDisplays,
    ProbeVdd,
    InstallVdd,
    Start(OutputMode),
    StartCalibration,
    Stop,
    /// Restart an active output in another mode, or no-op when idle.
    SwitchMode(OutputMode),
    ToggleOutput,
    ToggleModeAb,
    Emergency,
    /// Park the idle adapter without uninstalling its driver.
    ShutdownVirtualDisplay,
    /// Final cleanup then exit the engine thread.
    Shutdown,
}

/// Runtime handles shared between threads. These are deliberately tiny and
/// lock-free where the hotkey path needs deterministic behavior.
#[derive(Clone)]
pub struct SharedControl {
    pub settings: std::sync::Arc<std::sync::Mutex<AppSettings>>,
    pub snapshot: std::sync::Arc<std::sync::Mutex<EngineSnapshot>>,
    /// Set by the watchdog and checked at the top of every engine loop.
    pub escape_requested: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Overlay/calibration window handle, published by the engine so the
    /// watchdog can synchronously hide it from its own thread.
    pub overlay_hwnd: std::sync::Arc<std::sync::atomic::AtomicIsize>,
}

impl Default for SharedControl {
    fn default() -> Self {
        Self {
            settings: std::sync::Arc::new(std::sync::Mutex::new(AppSettings::default())),
            snapshot: std::sync::Arc::new(std::sync::Mutex::new(EngineSnapshot::default())),
            escape_requested: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            overlay_hwnd: std::sync::Arc::new(std::sync::atomic::AtomicIsize::new(0)),
        }
    }
}

pub fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn format_luid(luid: u64) -> String {
    format!("{:08X}:{:08X}", (luid >> 32) as u32, luid as u32)
}

pub fn format_duration_ms(elapsed_ms: u64) -> String {
    let total_secs = elapsed_ms / 1000;
    let hours = total_secs / 3600;
    let minutes = (total_secs / 60) % 60;
    let seconds = total_secs % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}
