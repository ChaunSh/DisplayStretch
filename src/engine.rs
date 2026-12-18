//! Single capture/render engine thread and its lifecycle state machine.
//!
//! The engine owns every long-lived GPU/capture resource. It reacts to
//! `EngineCommand`s, reads live calibration/filter values from `SharedControl`
//! on every frame, and publishes an `EngineSnapshot` for the tray/UI thread.
//! All structural transitions (start, stop, switch, disconnect, emergency)
//! release resources in a deterministic order before publishing a new state.

use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::Result;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};

use crate::calibration::{Calibration, GeometryError, Rotation};
use crate::model::{
    ActiveMode, AppSettings, CaptureWindowInfo, DeviceKind, DisplayInfo, EngineCommand,
    EnginePhase, EngineSnapshot, LogEntry, LogLevel, MonitorKey, OutputMode, PerfStats,
    SharedControl, VirtualDisplayRuntime, unix_millis,
};
use crate::platform::capture_wgc::{CaptureSession, CaptureTarget};
use crate::platform::display_topo;
use crate::platform::render_d3d11::{
    OutputCreateOptions, OutputSurface, create_texture_srv, take_close_requested,
};
use crate::platform::runtime;
use crate::platform::vdd_bridge::{self, VddEnableRequest, VddProtocol};

const LOG_CAPACITY: usize = 160;
const START_TIMEOUT: Duration = Duration::from_secs(8);
const TOPOLOGY_POLL_INTERVAL: Duration = Duration::from_secs(1);
const WINDOW_POLL_INTERVAL: Duration = Duration::from_millis(250);
const PERF_SAMPLE_WINDOW: Duration = Duration::from_millis(500);

/// Spawn the capture/render engine on its own thread. Main owns the returned
/// join handle and must send `EngineCommand::Shutdown` before joining.
pub fn spawn_engine(
    shared: SharedControl,
    command_rx: Receiver<EngineCommand>,
) -> Result<JoinHandle<()>> {
    let handle = thread::Builder::new()
        .name("capture-render-engine".into())
        .spawn(move || {
            // WinRT is needed by WGC. If the thread was initialized in another
            // apartment by an OS component, continuing is still safe for WGC.
            let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
            let mut engine = Engine::new(shared, command_rx);
            engine.run();
        })
        .map_err(|error| anyhow::anyhow!("无法创建捕获与渲染引擎线程：{error}"))?;
    Ok(handle)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct VddConfigKey {
    width: u32,
    height: u32,
    refresh_hz: u32,
    gpu_friendly_name: String,
}

struct PerfTracker {
    window_start: Instant,
    presented_in_window: u32,
    captured_in_window: u32,
    fps: f32,
    capture_fps: f32,
    frame_ms: f32,
    frames_presented: u64,
    capture_frames: u64,
    present_failures: u64,
}

impl PerfTracker {
    fn new(now: Instant) -> Self {
        Self {
            window_start: now,
            presented_in_window: 0,
            captured_in_window: 0,
            fps: 0.0,
            capture_fps: 0.0,
            frame_ms: 0.0,
            frames_presented: 0,
            capture_frames: 0,
            present_failures: 0,
        }
    }

    fn note_presented(&mut self, submit_ms: f32, captured_frame: bool) {
        self.presented_in_window += 1;
        self.frames_presented += 1;
        if captured_frame {
            self.captured_in_window += 1;
            self.capture_frames += 1;
        }
        if submit_ms.is_finite() && submit_ms >= 0.0 {
            if self.frame_ms <= 0.0 {
                self.frame_ms = submit_ms;
            } else {
                self.frame_ms = self.frame_ms * 0.9 + submit_ms * 0.1;
            }
        }
    }

    fn sample(&mut self, now: Instant) -> Option<PerfStats> {
        let elapsed = now.duration_since(self.window_start);
        if elapsed < PERF_SAMPLE_WINDOW {
            return None;
        }
        let seconds = elapsed.as_secs_f32().max(0.001);
        self.fps = self.presented_in_window as f32 / seconds;
        self.capture_fps = self.captured_in_window as f32 / seconds;
        self.window_start = now;
        self.presented_in_window = 0;
        self.captured_in_window = 0;
        Some(PerfStats {
            fps: self.fps,
            frame_ms: self.frame_ms,
            capture_fps: self.capture_fps,
            frames_presented: self.frames_presented,
            capture_frames: self.capture_frames,
            present_failures: self.present_failures,
            sample_window_ms: elapsed.as_millis().min(u64::MAX as u128) as u64,
        })
    }
}

struct ActiveSession {
    // Drop order matters: the capture session must be released before the
    // output surface that owns the shared D3D11 device and its window. The
    // output surface is therefore declared last.
    capture: Option<CaptureSession>,
    mode: ActiveMode,
    target_key: MonitorKey,
    target_name: String,
    target_origin: (i32, i32),
    mirror_source: Option<MonitorKey>,
    output: OutputSurface,
    window_hwnd: Option<isize>,
    virtual_monitor: Option<MonitorKey>,
    source_summary: String,
    fill_canvas: bool,
    hdr_requested: bool,
    zero_copy: bool,
    single_gpu: bool,
    gpu_note: Option<String>,
    vdd_used: bool,
    selected_handle: Option<usize>,
    dragging: Option<usize>,
    left_was_down: bool,
    warned_invalid_quad: bool,
    perf: PerfTracker,
    started_at: Instant,
    last_topology_check: Instant,
    last_window_check: Instant,
    last_published_capture_size: Option<(u32, u32)>,
    ever_received_frame: bool,
    waiting_warning_shown: bool,
}

struct StartFailure {
    headline: String,
    detail: String,
}

impl StartFailure {
    fn new(headline: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            headline: headline.into(),
            detail: detail.into(),
        }
    }
}

enum StopReason {
    User,
    Switch,
    Emergency,
    Shutdown,
    Failure { headline: String, detail: String },
}

struct Engine {
    shared: SharedControl,
    rx: Receiver<EngineCommand>,
    logs: VecDeque<LogEntry>,
    next_seq: u64,
    started: Instant,
    session: Option<ActiveSession>,
    desktop_restore: Option<display_topo::DesktopRestore>,
    vdd_owned: bool,
    vdd_config: Option<VddConfigKey>,
    last_a_mode: OutputMode,
    last_tick_presented: bool,
}

impl Engine {
    fn new(shared: SharedControl, rx: Receiver<EngineCommand>) -> Self {
        let settings = lock_settings(&shared);
        let last_a_mode = if settings.mode == OutputMode::VirtualWide {
            OutputMode::MirrorPrimary
        } else {
            settings.mode
        };
        drop(settings);
        let engine = Self {
            shared,
            rx,
            logs: VecDeque::new(),
            next_seq: 1,
            started: Instant::now(),
            session: None,
            desktop_restore: None,
            vdd_owned: false,
            vdd_config: None,
            last_a_mode,
            last_tick_presented: false,
        };
        engine.update_snapshot(|snapshot| {
            snapshot.phase = EnginePhase::Idle;
            snapshot.status_headline = "空闲 · 等待开始输出".into();
            snapshot.status_detail = "内置屏优先作为信号源。开始输出时将自动检查扩展模式。".into();
            snapshot.logs.clear();
            snapshot.next_log_seq = 0;
        });
        engine
    }

    fn run(&mut self) {
        self.refresh_all(true);
        // 0.1.x captured the Windows primary. An old internal target can
        // therefore become the source on upgrade. Never mirror it onto itself.
        {
            let displays = self.snapshot().displays;
            let mut settings = lock_settings(&self.shared);
            if settings.mode == OutputMode::MirrorPrimary
                && settings.mirror_source.is_none()
                && settings.mirror_display(&displays).is_some_and(|d| {
                    d.device_kind == DeviceKind::Internal
                        && settings.target.as_ref().is_some_and(|k| {
                            k.same_connector(&d.key)
                                || (k.target_id == d.key.target_id
                                    && k.gdi_device.eq_ignore_ascii_case(&d.key.gdi_device))
                        })
                })
            {
                settings.target = None;
            }
        }
        let summary = {
            let snapshot = self.snapshot();
            format!(
                "发现 {} 个活动显示器、{} 个可捕获窗口；{}",
                snapshot.displays.len(),
                snapshot.windows.len(),
                snapshot.vdd.short_label()
            )
        };
        self.log_event(
            LogLevel::Info,
            format!("capture/render engine started — {summary}"),
        );

        loop {
            self.handle_escape_flag();

            if self.session.is_some() {
                // Drain pending commands without adding a fixed sleep before
                // every frame. Present(1,0) already paces calibration/output.
                let mut exit = false;
                loop {
                    match self.rx.try_recv() {
                        Ok(command) => {
                            if self.handle_command(command) {
                                exit = true;
                                break;
                            }
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            self.log_event(
                                LogLevel::Warn,
                                "command channel disconnected — engine exits",
                            );
                            exit = true;
                            break;
                        }
                    }
                }
                if exit {
                    break;
                }
                self.handle_escape_flag();
                self.tick_session();
                // With no new captured frame, wait briefly for a command or a
                // frame-arrival poll. A successful Present already blocks on
                // vsync, so never add extra delay to a presented frame.
                if self.session.is_some() && !self.last_tick_presented {
                    let is_calibration = matches!(
                        self.session.as_ref().map(|session| session.mode),
                        Some(ActiveMode::Calibration)
                    );
                    let wait = if is_calibration {
                        Duration::from_millis(4)
                    } else {
                        Duration::from_millis(2)
                    };
                    match self.rx.recv_timeout(wait) {
                        Ok(command) => {
                            if self.handle_command(command) {
                                break;
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => {
                            self.log_event(
                                LogLevel::Warn,
                                "command channel disconnected — engine exits",
                            );
                            break;
                        }
                    }
                }
            } else {
                match self.rx.recv() {
                    Ok(command) => {
                        if self.handle_command(command) {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        }

        if self.session.is_some() {
            self.stop_session(StopReason::Shutdown);
        }
        self.cleanup_vdd_on_exit();
        self.log_event(LogLevel::Info, "capture/render engine stopped");
    }

    // ------------------------------------------------------------------
    // Snapshot/logging helpers
    // ------------------------------------------------------------------

    fn snapshot(&self) -> EngineSnapshot {
        self.shared
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn update_snapshot<F: FnOnce(&mut EngineSnapshot)>(&self, update: F) {
        let mut snapshot = self
            .shared
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        update(&mut snapshot);
    }

    fn log_event(&mut self, level: LogLevel, message: impl Into<String>) {
        let message = message.into();
        let entry = LogEntry {
            seq: self.next_seq,
            elapsed_ms: self.started.elapsed().as_millis().min(u64::MAX as u128) as u64,
            level,
            message: message.clone(),
        };
        self.next_seq = self.next_seq.saturating_add(1);
        self.logs.push_back(entry);
        while self.logs.len() > LOG_CAPACITY {
            self.logs.pop_front();
        }
        match level {
            LogLevel::Info => log::info!("{message}"),
            LogLevel::Warn => log::warn!("{message}"),
            LogLevel::Error => log::error!("{message}"),
        }
        let log_list: Vec<LogEntry> = self.logs.iter().cloned().collect();
        let next_seq = self.next_seq;
        self.update_snapshot(|snapshot| {
            snapshot.logs = log_list;
            snapshot.next_log_seq = next_seq;
        });
    }

    fn set_error(&mut self, headline: impl Into<String>, detail: impl Into<String>) {
        let headline = headline.into();
        let detail = detail.into();
        self.log_event(LogLevel::Error, format!("{headline}: {detail}"));
        self.update_snapshot(|snapshot| {
            snapshot.phase = EnginePhase::Error;
            snapshot.active_mode = None;
            snapshot.active_target = None;
            snapshot.active_target_name.clear();
            snapshot.source_summary = "—".into();
            snapshot.output_size = None;
            snapshot.capture_size = None;
            snapshot.color_space.clear();
            snapshot.hdr_requested = false;
            snapshot.hdr_active = false;
            snapshot.color_fallback_reason = None;
            snapshot.perf = PerfStats::default();
            snapshot.zero_copy = false;
            snapshot.single_gpu = false;
            snapshot.gpu_affinity_note = None;
            snapshot.last_error = Some(detail.clone());
            snapshot.status_headline = headline.clone();
            snapshot.status_detail = detail;
        });
    }

    fn settings(&self) -> AppSettings {
        lock_settings(&self.shared).clone()
    }

    fn handle_escape_flag(&mut self) {
        if self
            .shared
            .escape_requested
            .swap(false, std::sync::atomic::Ordering::AcqRel)
            && self.session.is_some()
        {
            self.log_event(LogLevel::Warn, "escape flag observed — emergency stop");
            self.stop_session(StopReason::Emergency);
        }
    }

    // ------------------------------------------------------------------
    // Topology / VDD refresh
    // ------------------------------------------------------------------

    fn refresh_all(&mut self, log_summary: bool) {
        let displays = display_topo::connected_displays();
        let windows = display_topo::list_capture_windows();
        let mut vdd = vdd_bridge::probe();
        vdd.display_present = displays.iter().any(|display| display.is_vdd);
        let display_count = displays.len();
        let window_count = windows.len();
        let vdd_short = vdd.short_label().to_string();
        self.update_snapshot(|snapshot| {
            snapshot.displays = displays;
            snapshot.windows = windows;
            snapshot.displays_refreshed_unix_ms = unix_millis();
            snapshot.vdd = vdd;
        });
        if log_summary {
            self.log_event(
                LogLevel::Info,
                format!("拓扑已刷新：{display_count} 个显示器，{window_count} 个窗口，{vdd_short}"),
            );
        }
    }

    fn refresh_vdd_snapshot(&mut self) {
        let displays = self.snapshot().displays;
        let mut status = vdd_bridge::probe();
        status.display_present = displays.iter().any(|display| display.is_vdd);
        self.update_snapshot(|snapshot| snapshot.vdd = status);
    }

    // ------------------------------------------------------------------
    // Command handling
    // ------------------------------------------------------------------

    /// Returns true when the engine should exit its loop.
    fn handle_command(&mut self, command: EngineCommand) -> bool {
        match command {
            EngineCommand::RefreshDisplays => self.refresh_all(true),
            EngineCommand::ProbeVdd => {
                self.refresh_vdd_snapshot();
                let status = self.snapshot().vdd;
                self.log_event(
                    if status.ready() {
                        LogLevel::Info
                    } else {
                        LogLevel::Warn
                    },
                    format!("VDD 检测：{} — {}", status.short_label(), status.detail),
                );
            }
            EngineCommand::Start(mode) => self.start_output(mode),
            EngineCommand::StartCalibration => self.start_calibration(),
            EngineCommand::Stop => self.command_stop(),
            EngineCommand::SwitchMode(mode) => self.command_switch_mode(mode),
            EngineCommand::ToggleOutput => self.command_toggle_output(),
            EngineCommand::ToggleModeAb => self.command_toggle_mode_ab(),
            EngineCommand::Emergency => {
                self.shared
                    .escape_requested
                    .store(false, std::sync::atomic::Ordering::Release);
                if self.session.is_some() {
                    self.stop_session(StopReason::Emergency);
                }
            }
            EngineCommand::ShutdownVirtualDisplay => self.command_shutdown_virtual_display(),
            EngineCommand::Shutdown => {
                self.stop_session(StopReason::Shutdown);
                return true;
            }
        }
        false
    }

    fn command_stop(&mut self) {
        if self.session.is_some() {
            self.stop_session(StopReason::User);
        } else if self.snapshot().phase == EnginePhase::Error {
            self.update_snapshot(|snapshot| {
                snapshot.phase = EnginePhase::Idle;
                snapshot.last_error = None;
                snapshot.emergency_triggered = false;
                snapshot.status_headline = "空闲 · 等待开始输出".into();
                snapshot.status_detail = "错误状态已清除。请检查设置后重新开始输出。".into();
            });
            self.log_event(LogLevel::Info, "错误状态已由用户清除；当前空闲");
        }
    }

    fn command_switch_mode(&mut self, mode: OutputMode) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        if let ActiveMode::Output(current) = session.mode {
            if current == mode {
                return;
            }
        }
        self.log_event(
            LogLevel::Info,
            format!(
                "切换输出模式为 {}（将重新创建捕获与输出资源）",
                mode.label()
            ),
        );
        self.stop_session(StopReason::Switch);
        self.start_output(mode);
    }

    fn command_toggle_output(&mut self) {
        if self.session.is_some() {
            self.stop_session(StopReason::User);
        } else {
            let mode = self.settings().mode;
            self.start_output(mode);
        }
    }

    fn command_toggle_mode_ab(&mut self) {
        let Some(session) = self.session.as_ref() else {
            self.log_event(LogLevel::Info, "切换模式热键：当前没有输出，忽略");
            return;
        };
        let ActiveMode::Output(current) = session.mode else {
            self.log_event(LogLevel::Info, "切换模式热键：校准模式下忽略");
            return;
        };
        let next = if current == OutputMode::VirtualWide {
            self.last_a_mode
        } else {
            OutputMode::VirtualWide
        };
        if next == current {
            return;
        }
        self.log_event(
            LogLevel::Info,
            format!("热键切换模式：{} → {}", current.code(), next.code()),
        );
        self.stop_session(StopReason::Switch);
        self.start_output(next);
    }

    fn command_shutdown_virtual_display(&mut self) {
        if self.session.is_some() {
            self.stop_session(StopReason::User);
        }
        if self.vdd_owned {
            self.disable_vdd_best_effort("用户请求关闭虚拟屏", true);
        } else {
            let detached = match display_topo::detach_vdd_displays() {
                Ok(n) => {
                    if n > 0 {
                        self.log_event(
                            LogLevel::Info,
                            format!("已从 Windows 桌面分离 {n} 个 VDD 虚拟屏（无幽灵副屏残留）"),
                        );
                    }
                    true
                }
                Err(err) => {
                    self.log_event(
                        LogLevel::Warn,
                        format!("从 Windows 桌面分离 VDD 虚拟屏失败：{err}"),
                    );
                    false
                }
            };
            // On upstream VDD 26.12.x, sending SETDISPLAYCOUNT 0 + RELOAD_DRIVER
            // does not remove the display and crashes WUDFHost.exe via
            // ReloadDriver(hPipe). Only use the pipe disable path when desktop
            // detachment failed or the explicit legacy protocol is selected.
            if !detached || vdd_bridge::effective_protocol() == VddProtocol::LegacyColon {
                let status = vdd_bridge::probe();
                if status.ready() {
                    match vdd_bridge::disable_display() {
                        Ok(()) => self.log_event(LogLevel::Info, "已发送 VDD 显示计数关闭指令"),
                        Err(error) => self
                            .log_event(LogLevel::Warn, format!("关闭 VDD 虚拟屏失败：{error:#}")),
                    }
                } else if !detached {
                    self.log_event(
                        LogLevel::Info,
                        format!("VDD 当前未就绪，无需关闭虚拟屏（{}）", status.detail),
                    );
                }
            }
            self.refresh_all(false);
        }
    }

    // ------------------------------------------------------------------
    // Start output (A1 / A2 / A3 / B)
    // ------------------------------------------------------------------

    // Resolve once before switching Windows modes, then rebind by adapter/target
    // rather than reusing HMONITORs, coordinates or GDI names from a clone.
    fn prepare_desktop(
        &mut self,
        settings: &AppSettings,
        mirror: bool,
    ) -> Result<AppSettings, StartFailure> {
        self.update_snapshot(|s| s.desktop_notice = None);
        let connected = display_topo::connected_displays();
        // Keep automatic routing bound to the devices the user last saw.
        // Replacing an unplugged target is a new decision, not a continuation.
        let previous = self.snapshot().displays;
        let mut request = settings.clone();
        if let Some(chosen) = settings.output_display(&previous) {
            request.target = Some(chosen.key.clone());
        }
        if mirror {
            if let Some(chosen) = settings.mirror_display(&previous) {
                request.mirror_source = Some(chosen.key.clone());
            }
        }
        let settings = &request;
        let target = settings.output_display(&connected).ok_or_else(|| {
            StartFailure::new(
                "输出目标不可用",
                "请连接外接屏，或在输出控制页选择输出目标。",
            )
        })?;
        let source = if mirror {
            let d = settings
                .mirror_display(&connected)
                .ok_or_else(|| StartFailure::new("信号源不可用", "请选择已连接的信号源屏幕。"))?;
            if d.key.same_connector(&target.key) {
                return Err(StartFailure::new(
                    "信号源与目标相同",
                    "屏幕镜像需要两个不同的显示器。",
                ));
            }
            Some(d)
        } else {
            None
        };
        let needs_desktop = needs_extension(&connected, source, target);
        let switched = display_topo::DesktopRestore::extend_if_needed(needs_desktop)
            .map_err(|e| StartFailure::new("显示模式切换失败", e))?;
        let changed = switched.is_some();
        if let Some(restore) = switched {
            if self.desktop_restore.is_none() {
                self.desktop_restore = Some(restore);
            }
            self.log_event(
                LogLevel::Info,
                "已切换为 Windows 扩展模式，正在重新识别显示器",
            );
        }
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            let active = display_topo::enumerate_displays();
            let resolve = |d: &DisplayInfo| active.iter().find(|a| a.key.same_connector(&d.key));
            let bound_source = source.and_then(resolve);
            if let Some(bound) = resolve(target) {
                if (!mirror
                    || bound_source.is_some_and(|d| d.key.gdi_device != bound.key.gdi_device))
                    && (!changed
                        || (display_topo::independent_desktops()
                            && (!needs_desktop
                                || active.iter().filter(|d| !d.is_vdd).count() >= 2)))
                {
                    let mut pinned = settings.clone();
                    pinned.target = Some(bound.key.clone());
                    if mirror {
                        pinned.mirror_source = bound_source.map(|d| d.key.clone());
                    }
                    if changed {
                        if let Some(restore) = &mut self.desktop_restore {
                            restore.remember(&active);
                        }
                    }
                    self.update_snapshot(|s| {
                        s.displays = active;
                        s.extended_by_app = self.desktop_restore.is_some();
                    });
                    return Ok(pinned);
                }
            }
            if !changed
                || Instant::now() >= deadline
                || self
                    .shared
                    .escape_requested
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                return Err(StartFailure::new(
                    "显示器未就绪",
                    "无法建立独立的扩展桌面，已取消输出。请检查屏幕连接或按 Win + P 选择扩展。",
                ));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn restore_desktop(&mut self) {
        if let Some(restore) = self.desktop_restore.take() {
            match restore.restore() {
                Ok(()) => self.log_event(LogLevel::Info, "已恢复输出前的 Windows 显示模式"),
                Err(error) => {
                    self.update_snapshot(|s| s.desktop_notice = Some(error.clone()));
                    self.log_event(LogLevel::Warn, error);
                }
            }
            self.update_snapshot(|s| s.extended_by_app = false);
        }
        let displays = display_topo::connected_displays();
        self.update_snapshot(|s| {
            s.active_source = None;
            s.displays = displays;
        });
    }

    fn start_settings(&self) -> AppSettings {
        let mut settings = self.settings();
        let snapshot = self
            .shared
            .snapshot
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if snapshot.phase == EnginePhase::Stopping {
            // A mode switch must not redirect an existing automatic choice
            // if another external monitor was connected in the meantime.
            settings.target = snapshot.active_target.clone().or(settings.target);
        }
        settings
    }

    fn start_output(&mut self, mode: OutputMode) {
        if self.session.is_some() {
            self.stop_session(StopReason::Switch);
        }
        let mut settings = self.start_settings();
        settings.mode = mode;
        self.update_snapshot(|snapshot| {
            snapshot.phase = EnginePhase::Starting;
            snapshot.active_mode = None;
            snapshot.active_target = settings.target.clone();
            snapshot.last_error = None;
            snapshot.emergency_triggered = false;
            snapshot.status_headline = format!("正在准备 {}", mode.label());
            snapshot.status_detail = "正在检查信号源、输出目标和 Windows 显示模式…".into();
            snapshot.perf = PerfStats::default();
            snapshot.hdr_requested = settings.hdr_enabled;
            snapshot.hdr_active = false;
            snapshot.color_fallback_reason = None;
            snapshot.color_space.clear();
            snapshot.zero_copy = false;
            snapshot.single_gpu = false;
        });
        self.log_event(
            LogLevel::Info,
            format!(
                "开始输出请求：{}；目标={}；源={}",
                mode.label(),
                settings
                    .target
                    .as_ref()
                    .map(|key| key.gdi_device.as_str())
                    .unwrap_or("自动选择外接屏"),
                start_request_source_label(mode, &settings.source)
            ),
        );

        let vdd_state_before = (self.vdd_owned, self.vdd_config.clone());
        match self
            .prepare_desktop(&settings, mode == OutputMode::MirrorPrimary)
            .and_then(|pinned| self.try_start_output(mode, &pinned))
        {
            Ok(session) => {
                if mode != OutputMode::VirtualWide {
                    self.last_a_mode = mode;
                }
                let hwnd = session.output.hwnd();
                let headline = session.source_summary.clone();
                let active_source = session
                    .mirror_source
                    .clone()
                    .or_else(|| session.virtual_monitor.clone());
                lock_settings(&self.shared).mode = mode;
                let detail = if mode == OutputMode::Window {
                    "Windows 扩展屏输出中。若窗口最小化、关闭或被捕获保护，输出会立即安全停止；受 DRM/HDCP 保护的窗口可能只能得到黑屏提示。"
                } else {
                    "关闭控制面板后输出会继续，可从系统托盘重新打开。"
                };
                let target_key = session.target_key.clone();
                let target_name = session.target_name.clone();
                let output_size_arr = [session.output.size().0, session.output.size().1];
                let output_size = Some(output_size_arr);
                let color_space = session.output.color_space_label().to_string();
                let hdr_active = session.output.hdr_active();
                let hdr_fallback = session.output.hdr_fallback_reason().map(str::to_string);
                let hdr_requested = session.hdr_requested;
                let zero_copy = session.zero_copy;
                let single_gpu = session.single_gpu;
                let gpu_note = session.gpu_note.clone();
                let vdd_used = session.vdd_used;
                let capture_size = session.capture.as_ref().map(|capture| {
                    let (w, h) = capture.texture_size();
                    [w, h]
                });
                let virtual_runtime = if let Some(monitor) = &session.virtual_monitor {
                    let actual = display_topo::enumerate_displays()
                        .into_iter()
                        .find(|display| display.key == *monitor);
                    Some((monitor.clone(), actual))
                } else {
                    None
                };
                self.session = Some(session);
                self.shared
                    .overlay_hwnd
                    .store(hwnd, std::sync::atomic::Ordering::Release);
                self.update_snapshot(|snapshot| {
                    snapshot.phase = EnginePhase::Running;
                    snapshot.active_mode = Some(ActiveMode::Output(mode));
                    snapshot.active_source = active_source;
                    snapshot.source_summary = headline.clone();
                    snapshot.active_target = Some(target_key);
                    snapshot.active_target_name = target_name;
                    snapshot.output_size = output_size;
                    snapshot.capture_size = capture_size;
                    snapshot.color_space = color_space;
                    snapshot.hdr_requested = hdr_requested;
                    snapshot.hdr_active = hdr_active;
                    snapshot.color_fallback_reason = hdr_fallback;
                    snapshot.zero_copy = zero_copy;
                    snapshot.single_gpu = single_gpu;
                    snapshot.gpu_affinity_note = gpu_note;
                    snapshot.perf = PerfStats::default();
                    snapshot.status_headline = format!("运行中 · {}", headline);
                    snapshot.status_detail = detail.into();
                    snapshot.last_error = None;
                    snapshot.emergency_triggered = false;
                    if vdd_used {
                        snapshot.vdd.display_present = true;
                    }
                });
                if let Some((monitor, actual)) = virtual_runtime {
                    let actual = actual.unwrap_or_else(|| crate::model::DisplayInfo {
                        key: monitor.clone(),
                        ..Default::default()
                    });
                    self.update_snapshot(|snapshot| {
                        snapshot.virtual_display = VirtualDisplayRuntime {
                            active: true,
                            width: actual.width,
                            height: actual.height,
                            refresh_hz: self.settings().virtual_display.refresh_hz,
                            adapter_name: actual.adapter_name.clone(),
                            same_adapter_as_target: actual.key.adapter_luid
                                == snapshot
                                    .active_target
                                    .as_ref()
                                    .map(|key| key.adapter_luid)
                                    .unwrap_or(0),
                            virtual_monitor: Some(monitor),
                        };
                    });
                }
                let summary = match &self.session {
                    Some(session) => format!(
                        "{} → {} ({}×{})，{}，single_gpu={}，zero_copy={}",
                        session.mode.label(),
                        session.target_name,
                        output_size_arr[0],
                        output_size_arr[1],
                        self.session
                            .as_ref()
                            .map(|s| s.output.color_space_label())
                            .unwrap_or(""),
                        single_gpu,
                        zero_copy
                    ),
                    None => String::new(),
                };
                self.log_event(LogLevel::Info, format!("输出已开始：{summary}"));
                let (gpu_note, hdr_fallback) = match &self.session {
                    Some(session) => (
                        session.gpu_note.clone(),
                        session.output.hdr_fallback_reason().map(str::to_owned),
                    ),
                    None => (None, None),
                };
                if let Some(note) = gpu_note {
                    self.log_event(LogLevel::Warn, note);
                }
                if let Some(reason) = hdr_fallback {
                    self.log_event(LogLevel::Warn, format!("HDR 已回退到 SDR：{reason}"));
                }
            }
            Err(failure) => {
                let changed =
                    vdd_state_before.0 != self.vdd_owned || vdd_state_before.1 != self.vdd_config;
                if changed && self.vdd_owned {
                    self.disable_vdd_best_effort("启动失败后的 VDD 回滚", true);
                }
                self.restore_desktop();
                self.update_snapshot(|snapshot| {
                    snapshot.perf = PerfStats::default();
                    snapshot.zero_copy = false;
                    snapshot.single_gpu = false;
                    snapshot.hdr_active = false;
                    snapshot.color_space.clear();
                });
                self.set_error(failure.headline, failure.detail);
            }
        }
    }

    fn try_start_output(
        &mut self,
        mode: OutputMode,
        settings: &AppSettings,
    ) -> std::result::Result<ActiveSession, StartFailure> {
        let target_key = settings
            .target
            .clone()
            .filter(MonitorKey::is_valid)
            .ok_or_else(|| StartFailure::new("未选择输出目标", "请在“输出控制”中选择输出目标。"))?;

        let displays = display_topo::enumerate_displays();
        let target = displays
            .iter()
            .find(|display| display.key == target_key)
            .cloned()
            .ok_or_else(|| {
                StartFailure::new(
                    "目标显示器不可用",
                    format!(
                        "上次选择的目标 {}（{}）已断开或显示拓扑已变化。请刷新列表并重新手动选择。",
                        target_key.gdi_device,
                        target_key.luid_text()
                    ),
                )
            })?;
        let target_display_name = target.display_title();
        let mut window_hwnd: Option<isize> = None;
        let mut source_display_luid: Option<u64> = None;
        let mut virtual_monitor: Option<DisplayInfo> = None;
        let mut vdd_used = false;
        let capture_target: CaptureTarget;
        let source_summary;

        match mode {
            OutputMode::MirrorPrimary => {
                let source = settings
                    .mirror_display(&displays)
                    .filter(|s| s.key.gdi_device != target.key.gdi_device)
                    .ok_or_else(|| {
                        StartFailure::new("信号源不可用", "请选择与输出目标不同的屏幕。")
                    })?;
                let handle =
                    display_topo::monitor_handle_for_key(&source.key).ok_or_else(|| {
                        StartFailure::new("信号源已断开", "无法定位所选屏幕，请刷新设备列表。")
                    })?;
                source_display_luid = Some(source.key.adapter_luid);
                capture_target = CaptureTarget::Monitor(handle);
                source_summary = format!(
                    "{} {}×{}（{}）→ {}",
                    source.device_kind.label(),
                    source.width,
                    source.height,
                    source.key.gdi_device,
                    target_display_name
                );
            }
            OutputMode::Window => {
                let (hwnd, saved_title) = settings.source.window().ok_or_else(|| {
                    StartFailure::new(
                        "A2 尚未选择窗口",
                        "请在左侧“信号源”下拉框中选择一个仍然打开的窗口。",
                    )
                })?;
                if hwnd == 0 {
                    return Err(StartFailure::new(
                        "A2 尚未选择窗口",
                        "窗口句柄为空，请重新选择。",
                    ));
                }
                let hwnd = hwnd as isize;
                let state = runtime::window_state(hwnd);
                if !state.exists {
                    return Err(StartFailure::new(
                        "源窗口已关闭",
                        "之前选择的窗口已不存在（句柄可能已被系统回收）。请刷新窗口列表并重新选择。",
                    ));
                }
                if !state.visible {
                    return Err(StartFailure::new(
                        "源窗口不可见",
                        "之前选择的窗口当前不可见（可能被隐藏）。请恢复窗口后重新开始输出。",
                    ));
                }
                if state.minimized {
                    return Err(StartFailure::new(
                        "源窗口已最小化",
                        "Windows.Graphics.Capture 无法捕获最小化窗口。请先还原窗口，再重新开始输出。",
                    ));
                }
                if state.capture_protected {
                    return Err(StartFailure::new(
                        "源窗口禁止捕获",
                        "该窗口设置了捕获保护（WDA_EXCLUDEFROMCAPTURE / WDA_MONITOR）。请更换源窗口；这是 Windows 的隐私限制。",
                    ));
                }
                if state.title.trim() != saved_title.trim() {
                    return Err(StartFailure::new(
                        "源窗口已变化",
                        format!(
                            "句柄当前对应的窗口标题为“{}”，与选择时保存的“{}”不一致。原窗口可能已关闭并被复用，请刷新窗口列表后重新选择。",
                            state.title, saved_title
                        ),
                    ));
                }
                window_hwnd = Some(hwnd);
                capture_target = CaptureTarget::Window(hwnd);
                source_summary = format!("窗口“{}”→ {}", state.title, target_display_name);
            }
            OutputMode::VirtualStandard | OutputMode::VirtualWide => {
                let prefs = &settings.virtual_display;
                let resolution = prefs
                    .resolution_for(
                        mode,
                        &settings.calibration,
                        target.width,
                        target.height,
                        settings.calibration.rotation,
                    )
                    .map_err(|error| {
                        StartFailure::new(
                            "虚拟屏分辨率无效",
                            format!(
                                "{error}。请减小校准参数，或在“驱动与高级设置”中调整/手动覆写虚拟屏分辨率。"
                            ),
                        )
                    })?;
                let (want_w, want_h) = resolution;
                let gpu_name = if target.adapter_name.trim().is_empty() {
                    "default".to_string()
                } else {
                    target.adapter_name.clone()
                };
                let key = VddConfigKey {
                    width: want_w,
                    height: want_h,
                    refresh_hz: prefs.refresh_hz,
                    gpu_friendly_name: gpu_name.clone(),
                };
                let already_configured = self.vdd_owned && self.vdd_config.as_ref() == Some(&key);
                if already_configured {
                    // Reuse the virtual display created by a previous session.
                    let refreshed = display_topo::enumerate_displays();
                    if let Some(display) = refreshed.iter().find(|display| {
                        display.is_vdd
                            && display.key != target_key
                            && display.width == want_w
                            && display.height == want_h
                    }) {
                        virtual_monitor = Some(display.clone());
                        vdd_used = true;
                    } else {
                        return Err(StartFailure::new(
                            "VDD 虚拟屏未出现",
                            format!(
                                "已配置的 VDD 虚拟屏 {}×{}@{}Hz 当前不在显示拓扑中。请重试；如仍失败，先关闭虚拟屏再重新开始输出。",
                                want_w, want_h, prefs.refresh_hz
                            ),
                        ));
                    }
                } else if let Some(existing) = find_matching_vdd_display(
                    &displays,
                    &target_key,
                    want_w,
                    want_h,
                    prefs.refresh_hz,
                    &gpu_name,
                ) {
                    // An active VDD monitor with the exact requested resolution,
                    // compatible refresh rate, and matching GPU is already in the
                    // topology. Reuse it directly without triggering a redundant
                    // UAC elevation and PnP device restart.
                    self.log_event(
                        LogLevel::Info,
                        format!(
                            "VDD：复用当前拓扑中已就绪的虚拟屏 {}×{}@{:.2}Hz（{}，GPU={}），无需重新提权配置",
                            existing.width,
                            existing.height,
                            existing.refresh_hz,
                            existing.key.gdi_device,
                            if existing.adapter_name.is_empty() {
                                "未知"
                            } else {
                                existing.adapter_name.as_str()
                            }
                        ),
                    );
                    virtual_monitor = Some(existing);
                    vdd_used = true;
                } else {
                    let mut probe = vdd_bridge::probe();
                    probe.display_present = displays.iter().any(|display| display.is_vdd);
                    let ready = probe.ready();
                    let detail = probe.detail.clone();
                    self.update_snapshot(|snapshot| snapshot.vdd = probe);
                    if !ready {
                        return Err(StartFailure::new(
                            "VDD 虚拟显示器未就绪",
                            format!(
                                "{}。当前仅模式 A1 / A2 可用。请按 README 的 VDD 章节安装或修复驱动，然后重新检测并刷新显示拓扑。",
                                if detail.trim().is_empty() {
                                    "官方 Virtual-Display-Driver 未运行".to_string()
                                } else {
                                    detail
                                }
                            ),
                        ));
                    }
                    let before: HashSet<MonitorKey> =
                        displays.iter().map(|display| display.key.clone()).collect();
                    let mut attached_without_uac = false;
                    if vdd_bridge::configured_gpu_matches(&gpu_name) {
                        match display_topo::try_attach_vdd_display(want_w, want_h, prefs.refresh_hz)
                        {
                            Ok(Some(gdi)) => {
                                self.log_event(
                                    LogLevel::Info,
                                    format!(
                                        "VDD：驱动已提供 {}×{}@{}Hz 且 GPU 匹配（{}），已通过用户态扩展显示附加 {gdi}，无需 UAC 提权",
                                        want_w, want_h, prefs.refresh_hz, gpu_name
                                    ),
                                );
                                self.vdd_owned = true;
                                self.vdd_config = Some(key.clone());
                                attached_without_uac = true;
                            }
                            Ok(None) => {}
                            Err(err) => {
                                log::warn!(
                                    "VDD: 用户态尝试附加已就绪模式失败，回退提权助手配置：{err}"
                                );
                            }
                        }
                    }

                    if !attached_without_uac {
                        self.log_event(
                            LogLevel::Info,
                            format!(
                                "VDD：请求创建 {}×{}@{}Hz，GPU={}；如出现 UAC 提示请确认以写入 VDD 配置",
                                want_w, want_h, prefs.refresh_hz, gpu_name
                            ),
                        );
                        // May block on the UAC dialog. The snapshot already shows
                        // Phase::Starting and the UI/tray thread stays responsive.
                        vdd_bridge::enable_display(&VddEnableRequest {
                            width: want_w,
                            height: want_h,
                            refresh_hz: prefs.refresh_hz,
                            gpu_friendly_name: gpu_name,
                        })
                        .map_err(|error| {
                            let text = format!("{error:#}");
                            let headline = if text.contains("取消") || text.contains("cancel") {
                                "已取消 UAC 提权"
                            } else {
                                "VDD 配置失败"
                            };
                            StartFailure::new(
                                headline,
                                format!(
                                    "{text}。模式 A1 / A2 仍可使用。若为 UAC 取消，请重新开始并允许提权；若 VDD 未安装，请参考 README。"
                                ),
                            )
                        })?;
                        self.vdd_owned = true;
                        self.vdd_config = Some(key);
                        // If Windows remembered the VDD monitor as "Disconnected",
                        // restarting the driver leaves it detached; attach it as an
                        // independent extended display when it advertises the mode.
                        if let Ok(Some(gdi)) =
                            display_topo::try_attach_vdd_display(want_w, want_h, prefs.refresh_hz)
                        {
                            self.log_event(
                                LogLevel::Info,
                                format!("VDD：已在配置重载后自动扩展附加虚拟屏 {gdi}"),
                            );
                        }
                    }
                    let (found, latest_displays) =
                        wait_for_vdd_display(&before, &target_key, (want_w, want_h), START_TIMEOUT);
                    self.update_snapshot(|snapshot| snapshot.displays = latest_displays);
                    let display = found.ok_or_else(|| {
                        StartFailure::new(
                            "VDD 虚拟屏创建超时",
                            format!(
                                "已请求 VDD 创建 {}×{}@{}Hz，但 {} 秒内没有在显示拓扑中发现新的虚拟显示器。请检查驱动日志或手动重试。",
                                want_w, want_h, prefs.refresh_hz, START_TIMEOUT.as_secs()
                            ),
                        )
                    })?;
                    if (display.width, display.height) != (want_w, want_h) {
                        return Err(StartFailure::new(
                            "VDD 虚拟屏分辨率未生效",
                            format!(
                                "期望 {}×{}，VDD 实际报告 {}×{}。请更新官方 VDD 驱动，或在高级设置中手动覆写为实际支持的分辨率。",
                                want_w, want_h, display.width, display.height
                            ),
                        ));
                    }
                    virtual_monitor = Some(display);
                    vdd_used = true;
                }

                let display = virtual_monitor
                    .as_ref()
                    .expect("virtual monitor was selected above");
                let handle = display_topo::monitor_handle_for_key(&display.key).ok_or_else(|| {
                    StartFailure::new(
                        "VDD 虚拟屏不可捕获",
                        "VDD 虚拟显示器已出现在拓扑中，但无法解析其 HMONITOR，不能开始 Windows.Graphics.Capture。",
                    )
                })?;
                source_display_luid = Some(display.key.adapter_luid);
                capture_target = CaptureTarget::Monitor(handle);
                source_summary = format!(
                    "VDD 虚拟屏 {}×{}（{}）→ {}",
                    want_w, want_h, display.key.gdi_device, target_display_name
                );
            }
        }

        // VDD attachment can renumber GDI desktops or change their origins.
        let target = if let Some(virtual_source) = &virtual_monitor {
            let active = display_topo::enumerate_displays();
            let current = settings
                .output_display(&active)
                .filter(|d| {
                    d.key.gdi_device != virtual_source.key.gdi_device
                        && (d.width, d.height) == (target.width, target.height)
                })
                .ok_or_else(|| {
                    StartFailure::new(
                        "扩展屏布局已变化",
                        "虚拟屏与目标屏必须位于不同的独立桌面，请重新选择。",
                    )
                })?;
            if !display_topo::independent_desktops() {
                return Err(StartFailure::new(
                    "虚拟屏未独立扩展",
                    "未能建立独立的虚拟扩展桌面，请检查显示设置。",
                ));
            }
            current.clone()
        } else {
            target
        };
        let options = OutputCreateOptions {
            x: target.x,
            y: target.y,
            width: target.width,
            height: target.height,
            adapter_luid: target.key.adapter_luid,
            hdr_requested: settings.hdr_enabled,
            hdr_supported: target.hdr_supported,
            hdr_enabled: target.hdr_enabled,
            sdr_white_nits: target.sdr_white_nits,
        };
        let output = OutputSurface::create(&options)
            .map_err(|error| StartFailure::new("无法创建输出窗口", format!("{error:#}")))?;

        // A VDD PnP restart can publish the new virtual monitor through
        // QueryDisplayConfig a few seconds before DWM/WGC accepts it as a
        // capture target. On this machine CreateForMonitor returns
        // E_INVALIDARG ("Could not capture the given monitor") during that
        // window, then succeeds. Retry only for VDD sources, re-resolving the
        // HMONITOR on every attempt because a device restart can change it.
        let vdd_capture_deadline = Instant::now() + Duration::from_secs(20);
        let mut vdd_capture_attempt: u32 = 0;
        let mut vdd_capture_last_error: Option<String> = None;
        let capture = loop {
            let attempt_target = if let Some(monitor) = &virtual_monitor {
                match display_topo::monitor_handle_for_key(&monitor.key) {
                    Some(handle) => CaptureTarget::Monitor(handle),
                    None => {
                        if Instant::now() >= vdd_capture_deadline {
                            let detail = vdd_capture_last_error.take().unwrap_or_else(|| {
                                "虚拟显示器在捕获启动期间从拓扑中消失".to_string()
                            });
                            return Err(StartFailure::new(
                                "无法开始 Windows.Graphics.Capture",
                                format!("{detail}。VDD 虚拟屏可能被重启或移除，请重试。"),
                            ));
                        }
                        thread::sleep(Duration::from_millis(250));
                        continue;
                    }
                }
            } else {
                capture_target
            };
            match CaptureSession::start(output.device(), attempt_target, settings.hdr_enabled) {
                Ok(session) => break session,
                Err(error)
                    if virtual_monitor.is_some() && Instant::now() < vdd_capture_deadline =>
                {
                    if vdd_capture_attempt == 0 || vdd_capture_attempt % 8 == 0 {
                        log::warn!(
                            "VDD: Windows.Graphics.Capture 捕获项目前尚不可用（尝试 {}）：{error:#}",
                            vdd_capture_attempt + 1
                        );
                    }
                    vdd_capture_attempt = vdd_capture_attempt.saturating_add(1);
                    vdd_capture_last_error = Some(format!("{error:#}"));
                    thread::sleep(Duration::from_millis(250));
                }
                Err(error) => {
                    return Err(StartFailure::new(
                        "无法开始 Windows.Graphics.Capture",
                        format!(
                            "{error:#}。请检查目标窗口是否已关闭/最小化、捕获目标是否可用，以及显卡驱动是否支持 WGC。"
                        ),
                    ));
                }
            }
        };

        let (source_luid, source_adapter_name, source_is_virtual) =
            if let Some(monitor) = &virtual_monitor {
                (
                    Some(monitor.key.adapter_luid),
                    Some(monitor.adapter_name.as_str()),
                    true,
                )
            } else {
                (source_display_luid, None, false)
            };
        let (same_gpu, gpu_note) =
            check_gpu_affinity(source_luid, source_adapter_name, source_is_virtual, &target);

        let now = Instant::now();
        log::debug!(
            "capture session ready: texture {:?}, content {:?}, format {:?}, free_threaded={}",
            capture.texture_size(),
            capture.content_size(),
            capture.pixel_format(),
            capture.is_free_threaded()
        );

        Ok(ActiveSession {
            capture: Some(capture),
            mode: ActiveMode::Output(mode),
            target_key: target.key.clone(),
            target_name: target_display_name,
            target_origin: (target.x, target.y),
            mirror_source: (mode == OutputMode::MirrorPrimary)
                .then(|| settings.mirror_source.clone())
                .flatten(),
            output,
            window_hwnd,
            virtual_monitor: virtual_monitor.map(|display| display.key),
            source_summary,
            fill_canvas: mode == OutputMode::VirtualWide,
            hdr_requested: settings.hdr_enabled,
            zero_copy: same_gpu,
            single_gpu: same_gpu,
            gpu_note,
            vdd_used,
            selected_handle: None,
            dragging: None,
            left_was_down: false,
            warned_invalid_quad: false,
            perf: PerfTracker::new(now),
            started_at: now,
            last_topology_check: now,
            last_window_check: now,
            last_published_capture_size: None,
            ever_received_frame: false,
            waiting_warning_shown: false,
        })
    }

    // ------------------------------------------------------------------
    // Start calibration (procedural HLSL layer, no capture)
    // ------------------------------------------------------------------

    fn start_calibration(&mut self) {
        if self.session.is_some() {
            self.stop_session(StopReason::Switch);
        }
        let settings = self.start_settings();
        self.update_snapshot(|snapshot| {
            snapshot.phase = EnginePhase::Starting;
            snapshot.active_mode = None;
            snapshot.active_target = settings.target.clone();
            snapshot.last_error = None;
            snapshot.emergency_triggered = false;
            snapshot.status_headline = "正在准备几何校准".into();
            snapshot.status_detail = "正在校验目标显示器并创建无边框校准输出…".into();
            snapshot.perf = PerfStats::default();
            snapshot.zero_copy = false;
            snapshot.single_gpu = false;
        });
        self.log_event(LogLevel::Info, "进入校准模式，校准图形由 HLSL 直接绘制");

        match self
            .prepare_desktop(&settings, false)
            .and_then(|pinned| self.try_start_calibration(&pinned))
        {
            Ok(session) => {
                let hwnd = session.output.hwnd();
                let output_size = [session.output.size().0, session.output.size().1];
                let target_key = session.target_key.clone();
                let target_name = session.target_name.clone();
                let color_space = session.output.color_space_label().to_string();
                let hdr_active = session.output.hdr_active();
                let hdr_fallback = session.output.hdr_fallback_reason().map(str::to_string);
                let hdr_requested = session.hdr_requested;
                let single_gpu = session.single_gpu;
                let gpu_note = session.gpu_note.clone();
                self.session = Some(session);
                self.shared
                    .overlay_hwnd
                    .store(hwnd, std::sync::atomic::Ordering::Release);
                self.update_snapshot(|snapshot| {
                    snapshot.phase = EnginePhase::Calibrating;
                    snapshot.active_mode = Some(ActiveMode::Calibration);
                    snapshot.active_target = Some(target_key);
                    snapshot.active_target_name = target_name;
                    snapshot.source_summary = "HLSL 程序化校准图形 → 目标屏".into();
                    snapshot.output_size = Some(output_size);
                    snapshot.capture_size = None;
                    snapshot.color_space = color_space.clone();
                    snapshot.hdr_requested = hdr_requested;
                    snapshot.hdr_active = hdr_active;
                    snapshot.color_fallback_reason = hdr_fallback;
                    snapshot.zero_copy = false;
                    snapshot.single_gpu = single_gpu;
                    snapshot.gpu_affinity_note = gpu_note;
                    snapshot.perf = PerfStats::default();
                    snapshot.status_headline = "校准中 · 观察 LED 墙并调整几何参数".into();
                    snapshot.status_detail = "修改边距、参考框宽高比、旋转或四角点会实时刷新副屏。方向键微调、Enter 完成、Esc 退出；全局逃生热键始终有效。".into();
                    snapshot.last_error = None;
                    snapshot.emergency_triggered = false;
                });
                self.log_event(
                    LogLevel::Info,
                    format!(
                        "校准模式已开始：输出 {}×{}，{}",
                        output_size[0], output_size[1], color_space
                    ),
                );
                if let Some(reason) = self
                    .session
                    .as_ref()
                    .and_then(|session| session.output.hdr_fallback_reason())
                {
                    self.log_event(LogLevel::Warn, format!("校准输出 HDR 回退 SDR：{reason}"));
                }
            }
            Err(failure) => {
                self.restore_desktop();
                self.set_error(failure.headline, failure.detail);
            }
        }
    }

    fn try_start_calibration(
        &mut self,
        settings: &AppSettings,
    ) -> std::result::Result<ActiveSession, StartFailure> {
        let target_key = settings
            .target
            .clone()
            .filter(MonitorKey::is_valid)
            .ok_or_else(|| {
                StartFailure::new(
                    "未选择输出目标",
                    "进入校准前，请先手动选择要显示校准图形的外接物理显示器。",
                )
            })?;
        let displays = display_topo::enumerate_displays();
        let target = displays
            .iter()
            .find(|display| display.key == target_key)
            .cloned()
            .ok_or_else(|| {
                StartFailure::new(
                    "目标显示器不可用",
                    "上次选择的目标显示器已断开或拓扑已变化。请刷新列表并重新选择。",
                )
            })?;
        let target_display_name = target.display_title();
        let options = OutputCreateOptions {
            x: target.x,
            y: target.y,
            width: target.width,
            height: target.height,
            adapter_luid: target.key.adapter_luid,
            hdr_requested: settings.hdr_enabled,
            hdr_supported: target.hdr_supported,
            hdr_enabled: target.hdr_enabled,
            sdr_white_nits: target.sdr_white_nits,
        };
        let output = OutputSurface::create(&options)
            .map_err(|error| StartFailure::new("无法创建校准输出窗口", format!("{error:#}")))?;
        let now = Instant::now();
        Ok(ActiveSession {
            capture: None,
            mode: ActiveMode::Calibration,
            target_key: target.key.clone(),
            target_name: target_display_name,
            target_origin: (target.x, target.y),
            mirror_source: None,
            output,
            window_hwnd: None,
            virtual_monitor: None,
            source_summary: "HLSL 校准图形".into(),
            fill_canvas: false,
            hdr_requested: settings.hdr_enabled,
            zero_copy: false,
            single_gpu: true,
            gpu_note: None,
            vdd_used: false,
            selected_handle: None,
            dragging: None,
            left_was_down: false,
            warned_invalid_quad: false,
            perf: PerfTracker::new(now),
            started_at: now,
            last_topology_check: now,
            last_window_check: now,
            last_published_capture_size: None,
            ever_received_frame: false,
            waiting_warning_shown: false,
        })
    }

    // ------------------------------------------------------------------
    // Per-frame engine tick
    // ------------------------------------------------------------------

    fn tick_session(&mut self) {
        self.last_tick_presented = false;
        if self.session.is_none() {
            return;
        }
        if take_close_requested() {
            self.stop_session(StopReason::Failure {
                headline: "输出已停止".into(),
                detail:
                    "输出窗口已关闭或已通过热键隐藏。捕获与交换链已释放；请检查设置后重新开始输出。"
                        .into(),
            });
            return;
        }
        if let Some(failure) = self.poll_session_health() {
            self.stop_session(StopReason::Failure {
                headline: failure.headline,
                detail: failure.detail,
            });
            return;
        }
        let settings = self.settings();
        let mode = match self.session.as_ref() {
            Some(session) => session.mode,
            None => return,
        };
        match mode {
            ActiveMode::Calibration => self.tick_calibration(&settings),
            ActiveMode::Output(_) => self.tick_output(&settings),
        }
    }

    fn poll_session_health(&mut self) -> Option<StartFailure> {
        let session = self.session.as_ref()?;
        let now = Instant::now();
        let check_topology =
            now.duration_since(session.last_topology_check) >= TOPOLOGY_POLL_INTERVAL;
        let check_window = session.window_hwnd.is_some()
            && now.duration_since(session.last_window_check) >= WINDOW_POLL_INTERVAL;
        let target_key = session.target_key.clone();
        let active_mode = session.mode;
        let expected_size = session.output.size();
        let window_hwnd = session.window_hwnd;
        let mut failure: Option<StartFailure> = None;

        if check_topology {
            let displays = display_topo::enumerate_displays();
            let target = displays
                .iter()
                .find(|display| display.key == target_key)
                .cloned();
            if session
                .mirror_source
                .as_ref()
                .is_some_and(|key| !displays.iter().any(|d| d.key == *key))
                || !display_topo::independent_desktops()
            {
                return Some(StartFailure::new(
                    "显示布局已变化",
                    "信号源已断开或 Windows 已退出扩展模式，输出已停止。",
                ));
            }
            self.update_snapshot(|snapshot| snapshot.displays = displays);
            match target {
                None => {
                    failure = Some(StartFailure::new(
                        "目标显示器已断开",
                        "输出目标已从显示拓扑中消失。引擎已立即停止捕获并释放全屏窗口与交换链，恢复空闲状态。",
                    ));
                }
                Some(display) => {
                    if (display.x, display.y) != session.target_origin {
                        failure = Some(StartFailure::new(
                            "目标位置已变化",
                            "显示器位置已变化，请重新开始输出。",
                        ));
                    } else if (display.width, display.height) != expected_size {
                        failure = Some(StartFailure::new(
                            "目标显示器模式已变化",
                            format!(
                                "输出目标分辨率从 {}×{} 变为 {}×{}。为避免坐标错误，已安全停止输出；请重新开始。",
                                expected_size.0, expected_size.1, display.width, display.height
                            ),
                        ));
                    }
                }
            }
            if let Some(session) = self.session.as_mut() {
                session.last_topology_check = now;
            }
        }

        if failure.is_none() && check_window {
            if let Some(hwnd) = window_hwnd {
                let state = runtime::window_state(hwnd);
                if let Some(session) = self.session.as_mut() {
                    session.last_window_check = now;
                }
                if !state.exists {
                    failure = Some(StartFailure::new(
                        "源窗口已关闭",
                        format!(
                            "{}：捕获源窗口已关闭，输出已立即停止并释放。请重新选择窗口。",
                            active_mode.label()
                        ),
                    ));
                } else if state.minimized {
                    failure = Some(StartFailure::new(
                        "源窗口已最小化",
                        "捕获源窗口被最小化，Windows.Graphics.Capture 无法继续提供有效画面。输出已安全停止；请还原窗口后重新开始。",
                    ));
                } else if !state.visible {
                    failure = Some(StartFailure::new(
                        "源窗口不可见",
                        "捕获源窗口被隐藏，输出已安全停止。请恢复窗口后重新开始。",
                    ));
                } else if state.capture_protected {
                    failure = Some(StartFailure::new(
                        "源窗口禁止捕获",
                        "源窗口启用了捕获保护（WDA_EXCLUDEFROMCAPTURE / WDA_MONITOR）。已停止输出；请更换窗口。",
                    ));
                }
            }
        }
        failure
    }

    fn tick_output(&mut self, settings: &AppSettings) {
        let now = Instant::now();
        let poll_result = {
            let session = match self.session.as_mut() {
                Some(session) => session,
                None => return,
            };
            match session.capture.as_mut() {
                Some(capture) => {
                    if capture.is_closed() {
                        Err(anyhow::anyhow!("GraphicsCaptureItem.Closed 已触发"))
                    } else {
                        capture.poll_frame()
                    }
                }
                None => Ok(None),
            }
        };

        let frame = match poll_result {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                self.maybe_warn_no_frames(now);
                self.publish_perf(now);
                return;
            }
            Err(error) => {
                self.stop_session(StopReason::Failure {
                    headline: "捕获已中断".into(),
                    detail: format!(
                        "Windows.Graphics.Capture 报告错误：{error:#}。源窗口/显示器可能已关闭、最小化、受 DRM/HDCP 保护或显卡设备已丢失。输出已安全停止。"
                    ),
                });
                return;
            }
        };

        let mut pending_logs: Vec<(LogLevel, String)> = Vec::new();
        let mut failure: Option<StartFailure> = None;
        let mut capture_size_changed: Option<(u32, u32)> = None;
        let mut presented = false;

        {
            let session = match self.session.as_mut() {
                Some(session) => session,
                None => return,
            };
            let width = session.output.size().0;
            let height = session.output.size().1;
            // WGC only defines the top-left content rectangle. Clamp all
            // sampling kernels to it even for a padded frame-pool texture.
            let source_size = (
                frame.content_size.0.min(frame.texture_size.0),
                frame.content_size.1.min(frame.texture_size.1),
            );
            let (content_w, content_h) = source_size;
            let source_aspect = content_w as f32 / content_h as f32;
            let mut cal = settings.calibration.clone();
            cal.sanitize();
            let mut plan_result =
                cal.render_plan(width, height, source_aspect, session.fill_canvas);
            if matches!(
                plan_result,
                Err(GeometryError::InvalidQuad(_) | GeometryError::DegenerateMatrix)
            ) && cal.perspective_enabled
            {
                if !session.warned_invalid_quad {
                    session.warned_invalid_quad = true;
                    if let Err(error) = &plan_result {
                        pending_logs.push((
                            LogLevel::Warn,
                            format!(
                                "四点透视无效，已临时回退到无透视映射（输出继续运行）：{error}"
                            ),
                        ));
                    }
                }
                cal.perspective_enabled = false;
                plan_result = cal.render_plan(width, height, source_aspect, session.fill_canvas);
            } else if plan_result.is_ok() {
                session.warned_invalid_quad = false;
            }

            match plan_result {
                Err(error) => {
                    failure = Some(StartFailure::new(
                        "几何参数无效",
                        format!("无法为当前帧计算有效映射：{error}。请重置几何参数后重试。"),
                    ));
                }
                Ok(plan) => match create_texture_srv(session.output.device(), frame.texture()) {
                    Err(error) => {
                        failure = Some(StartFailure::new(
                            "无法绑定捕获纹理",
                            format!("无法为 WGC 捕获纹理创建 Shader Resource View：{error:#}"),
                        ));
                    }
                    Ok(srv) => {
                        match session.output.render_capture(
                            &srv,
                            source_size,
                            frame.is_hdr(),
                            &plan,
                            settings.capture_filter,
                        ) {
                            Ok(()) => {
                                presented = true;
                                let submit_ms = session.output.last_submit_ms();
                                session.perf.note_presented(submit_ms, true);
                                session.ever_received_frame = true;
                                if session.last_published_capture_size != Some(source_size) {
                                    session.last_published_capture_size = Some(source_size);
                                    capture_size_changed = Some(source_size);
                                }
                            }
                            Err(error) => {
                                session.perf.present_failures += 1;
                                failure = Some(StartFailure::new(
                                    "输出渲染失败",
                                    format!(
                                        "无法呈现捕获帧：{error:#}。显卡设备可能已移除，输出已安全停止。"
                                    ),
                                ));
                            }
                        }
                    }
                },
            }
        }

        for (level, message) in pending_logs {
            self.log_event(level, message);
        }

        if let Some(failure) = failure {
            self.stop_session(StopReason::Failure {
                headline: failure.headline,
                detail: failure.detail,
            });
            return;
        }

        if let Some(size) = capture_size_changed {
            self.update_snapshot(|snapshot| {
                snapshot.capture_size = Some([size.0, size.1]);
            });
        }
        // Drop the checked-out WGC frame here, before the next poll. This
        // returns its pool buffer without any CPU copy having been made.
        drop(frame);
        self.publish_perf(now);
        self.last_tick_presented = presented;
    }

    fn maybe_warn_no_frames(&mut self, now: Instant) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if session.ever_received_frame || session.waiting_warning_shown {
            return;
        }
        let started_waiting = session
            .started_at
            .checked_add(Duration::from_secs(2))
            .unwrap_or(now);
        if now < started_waiting {
            return;
        }
        session.waiting_warning_shown = true;
        let headline = "捕获尚未产生画面";
        self.update_snapshot(|snapshot| {
            snapshot.status_detail = format!(
                "{headline}：Windows.Graphics.Capture 已启动但两秒内没有收到帧。窗口可能被完全遮挡、受 DRM/HDCP 保护或内容为受保护视频；请检查源窗口。"
            );
        });
        self.log_event(
            LogLevel::Warn,
            "WGC session has not delivered a frame within 2 seconds; source may be occluded, minimized or DRM/HDCP-protected",
        );
    }

    fn publish_perf(&mut self, now: Instant) {
        let stats = match self.session.as_mut() {
            Some(session) => session.perf.sample(now),
            None => None,
        };
        if let Some(stats) = stats {
            self.update_snapshot(|snapshot| snapshot.perf = stats);
        }
    }

    fn tick_calibration(&mut self, _settings: &AppSettings) {
        let now = Instant::now();
        let pointer = runtime::pointer_state();
        let mut dragging_updated = false;
        let mut failure: Option<StartFailure> = None;
        let mut presented = false;

        {
            let session = match self.session.as_mut() {
                Some(session) => session,
                None => return,
            };
            let hwnd = session.output.hwnd();
            let (width, height) = session.output.size();
            let width_f = width.max(1) as f32;
            let height_f = height.max(1) as f32;
            let left_down = pointer.map(|p| p.left_down).unwrap_or(false);
            let newly_pressed = left_down && !session.left_was_down;
            session.left_was_down = left_down;

            let mut hit: Option<usize> = None;
            let mut client_pos: Option<(i32, i32)> = None;
            if let Some(p) = pointer {
                if let Some((cx, cy)) = runtime::screen_to_client(hwnd, p.screen_x, p.screen_y) {
                    client_pos = Some((cx, cy));
                    if newly_pressed {
                        // Re-read the live calibration while hit-testing.
                        let persp_quad = {
                            let settings = lock_settings(&self.shared);
                            if settings.calibration.perspective_enabled {
                                Some(settings.calibration.quad)
                            } else {
                                None
                            }
                        };
                        if let Some(quad) = persp_quad {
                            let mut best_distance = 30.0_f32;
                            for (index, point) in quad.iter().enumerate() {
                                let hx = point[0] * width_f;
                                let hy = point[1] * height_f;
                                let dx = hx - cx as f32;
                                let dy = hy - cy as f32;
                                let distance = (dx * dx + dy * dy).sqrt();
                                if distance <= best_distance {
                                    best_distance = distance;
                                    hit = Some(index);
                                }
                            }
                        }
                    }
                }
            }

            if newly_pressed {
                if let Some(index) = hit {
                    session.selected_handle = Some(index);
                    session.dragging = Some(index);
                }
            }
            if !left_down {
                session.dragging = None;
            }
            // Moving the pointer while the left button is held drags the
            // selected normalized corner, clamped to [0,1].
            if let (Some(index), Some((cx, cy))) = (session.dragging, client_pos) {
                let nx = (cx as f32 / width_f).clamp(0.0, 1.0);
                let ny = (cy as f32 / height_f).clamp(0.0, 1.0);
                let changed = {
                    let mut settings = lock_settings(&self.shared);
                    let previous = settings.calibration.quad[index];
                    if (previous[0] - nx).abs() > 1.0e-5 || (previous[1] - ny).abs() > 1.0e-5 {
                        settings.calibration.quad[index] = [nx, ny];
                        settings.calibration.sanitize();
                        true
                    } else {
                        false
                    }
                };
                dragging_updated = changed;
                if changed {
                    log::debug!("calibration handle {index} moved to ({nx:.4}, {ny:.4})");
                }
            }
            let perspective_on = {
                let settings = lock_settings(&self.shared);
                settings.calibration.perspective_enabled
            };
            if !perspective_on {
                session.dragging = None;
                session.selected_handle = None;
            }

            let calibration = {
                let settings = lock_settings(&self.shared);
                settings.calibration.clone()
            };
            match session
                .output
                .render_calibration(&calibration, session.selected_handle)
            {
                Ok(()) => {
                    presented = true;
                    let submit_ms = session.output.last_submit_ms();
                    session.perf.note_presented(submit_ms, false);
                }
                Err(error) => {
                    session.perf.present_failures += 1;
                    failure = Some(StartFailure::new(
                        "校准输出渲染失败",
                        format!(
                            "无法呈现校准图形：{error:#}。显卡设备可能已移除，输出已安全停止。"
                        ),
                    ));
                }
            }
        }

        if dragging_updated {
            // The snapshot intentionally does not duplicate calibration data;
            // UI code reads it directly from `SharedControl.settings`.
        }
        if let Some(failure) = failure {
            self.stop_session(StopReason::Failure {
                headline: failure.headline,
                detail: failure.detail,
            });
            return;
        }
        if presented {
            self.publish_perf(now);
            self.last_tick_presented = true;
        }
    }

    // ------------------------------------------------------------------
    // Stopping, emergency cleanup and VDD lifecycle
    // ------------------------------------------------------------------

    fn stop_session(&mut self, reason: StopReason) {
        let Some(session) = self.session.take() else {
            if matches!(reason, StopReason::User) && self.snapshot().phase == EnginePhase::Error {
                self.command_stop();
            }
            if matches!(reason, StopReason::Emergency) {
                self.shared
                    .overlay_hwnd
                    .store(0, std::sync::atomic::Ordering::Release);
            }
            return;
        };

        let active_label = session.mode.label().to_string();
        let vdd_used = session.vdd_used;
        let is_failure = matches!(reason, StopReason::Failure { .. });
        let is_emergency = matches!(reason, StopReason::Emergency);
        let is_shutdown = matches!(reason, StopReason::Shutdown);
        let is_switch = matches!(reason, StopReason::Switch);

        // Stop the watchdog from posting to a window that is being destroyed.
        self.shared
            .overlay_hwnd
            .store(0, std::sync::atomic::Ordering::Release);
        // Dropping ActiveSession releases (in declaration order) the WGC
        // capture session first, then the output surface/swap chain/window.
        drop(session);

        let prefs = self.settings().virtual_display;
        if vdd_used
            && self.vdd_owned
            && (prefs.disable_on_exit || is_emergency || is_failure || is_switch || is_shutdown)
        {
            // Normal shutdown honours `disable_on_exit`; emergency, failure
            // and mode switches additionally remove the virtual display so a
            // ghost monitor cannot be left behind.
            if prefs.disable_on_exit || is_emergency || is_failure || is_switch {
                self.disable_vdd_best_effort("停止虚拟屏输出", true);
            }
        }

        self.update_snapshot(|s| s.active_source = None);
        if !is_switch {
            self.restore_desktop();
        }
        match reason {
            StopReason::User => {
                self.update_snapshot(|snapshot| {
                    snapshot.phase = EnginePhase::Idle;
                    snapshot.active_mode = None;
                    snapshot.active_target = None;
                    snapshot.active_target_name.clear();
                    snapshot.source_summary = "—".into();
                    snapshot.output_size = None;
                    snapshot.capture_size = None;
                    snapshot.color_space.clear();
                    snapshot.hdr_requested = false;
                    snapshot.hdr_active = false;
                    snapshot.color_fallback_reason = None;
                    snapshot.perf = PerfStats::default();
                    snapshot.zero_copy = false;
                    snapshot.single_gpu = false;
                    snapshot.gpu_affinity_note = None;
                    snapshot.status_headline = "空闲 · 输出已停止".into();
                    snapshot.status_detail = "输出窗口、捕获会话和交换链已释放。关闭控制面板时仅保留托盘；可按需重新开始输出。".into();
                    snapshot.last_error = None;
                    snapshot.emergency_triggered = false;
                    if !self.vdd_owned {
                        snapshot.virtual_display.active = false;
                        snapshot.virtual_display.virtual_monitor = None;
                    }
                });
                self.log_event(LogLevel::Info, format!("用户停止输出：{active_label}"));
            }
            StopReason::Switch => {
                self.update_snapshot(|snapshot| {
                    snapshot.phase = EnginePhase::Stopping;
                    snapshot.active_mode = None;
                    snapshot.source_summary = "—".into();
                    snapshot.output_size = None;
                    snapshot.capture_size = None;
                    snapshot.color_space.clear();
                    snapshot.hdr_requested = false;
                    snapshot.hdr_active = false;
                    snapshot.color_fallback_reason = None;
                    snapshot.perf = PerfStats::default();
                    snapshot.zero_copy = false;
                    snapshot.single_gpu = false;
                    snapshot.gpu_affinity_note = None;
                    snapshot.status_headline = "正在切换模式".into();
                    snapshot.status_detail =
                        "上一模式的输出窗口、捕获会话与交换链已释放，正在准备新模式…".into();
                    snapshot.last_error = None;
                    snapshot.emergency_triggered = false;
                    if !self.vdd_owned {
                        snapshot.virtual_display.active = false;
                        snapshot.virtual_display.virtual_monitor = None;
                    }
                });
                self.log_event(
                    LogLevel::Info,
                    format!("停止当前输出以切换模式：{active_label}"),
                );
            }
            StopReason::Emergency => {
                self.update_snapshot(|snapshot| {
                    snapshot.phase = EnginePhase::Idle;
                    snapshot.active_mode = None;
                    snapshot.active_target = None;
                    snapshot.active_target_name.clear();
                    snapshot.source_summary = "—".into();
                    snapshot.output_size = None;
                    snapshot.capture_size = None;
                    snapshot.color_space.clear();
                    snapshot.hdr_requested = false;
                    snapshot.hdr_active = false;
                    snapshot.color_fallback_reason = None;
                    snapshot.perf = PerfStats::default();
                    snapshot.zero_copy = false;
                    snapshot.single_gpu = false;
                    snapshot.gpu_affinity_note = None;
                    snapshot.status_headline = "已通过逃生热键停止输出".into();
                    snapshot.status_detail = "全屏输出窗口已立即隐藏，捕获会话和交换链已释放。请检查设置后再重新开始；如桌面仍被遮挡，可再次按逃生热键或从托盘退出。".into();
                    snapshot.last_error = None;
                    snapshot.emergency_triggered = true;
                    if !self.vdd_owned {
                        snapshot.virtual_display.active = false;
                        snapshot.virtual_display.virtual_monitor = None;
                    }
                });
                self.log_event(
                    LogLevel::Warn,
                    format!("逃生热键触发：已停止 {active_label} 并释放全部输出资源"),
                );
            }
            StopReason::Shutdown => {
                self.update_snapshot(|snapshot| {
                    snapshot.phase = EnginePhase::Idle;
                    snapshot.active_mode = None;
                    snapshot.active_target = None;
                    snapshot.active_target_name.clear();
                    snapshot.source_summary = "—".into();
                    snapshot.output_size = None;
                    snapshot.capture_size = None;
                    snapshot.color_space.clear();
                    snapshot.hdr_requested = false;
                    snapshot.hdr_active = false;
                    snapshot.color_fallback_reason = None;
                    snapshot.perf = PerfStats::default();
                    snapshot.zero_copy = false;
                    snapshot.single_gpu = false;
                    snapshot.gpu_affinity_note = None;
                    snapshot.status_headline = "正在退出".into();
                    snapshot.status_detail = "正在释放输出与捕获资源…".into();
                    snapshot.last_error = None;
                    snapshot.emergency_triggered = false;
                });
                self.log_event(
                    LogLevel::Info,
                    format!("应用退出：停止 {active_label} 并释放资源"),
                );
            }
            StopReason::Failure { headline, detail } => {
                self.update_snapshot(|snapshot| {
                    snapshot.phase = EnginePhase::Error;
                    snapshot.active_mode = None;
                    snapshot.active_target = None;
                    snapshot.active_target_name.clear();
                    snapshot.source_summary = "—".into();
                    snapshot.output_size = None;
                    snapshot.capture_size = None;
                    snapshot.color_space.clear();
                    snapshot.hdr_requested = false;
                    snapshot.hdr_active = false;
                    snapshot.color_fallback_reason = None;
                    snapshot.perf = PerfStats::default();
                    snapshot.zero_copy = false;
                    snapshot.single_gpu = false;
                    snapshot.gpu_affinity_note = None;
                    snapshot.status_headline = headline.clone();
                    snapshot.status_detail = detail.clone();
                    snapshot.last_error = Some(detail.clone());
                    snapshot.emergency_triggered = false;
                    if !self.vdd_owned {
                        snapshot.virtual_display.active = false;
                        snapshot.virtual_display.virtual_monitor = None;
                    }
                });
                self.log_event(
                    LogLevel::Error,
                    format!("输出已安全停止：{headline} — {detail}"),
                );
            }
        }
    }

    fn disable_vdd_best_effort(&mut self, context: &str, clear_runtime: bool) -> bool {
        if !self.vdd_owned {
            return true;
        }
        // Detach any active VDD display from the Windows desktop via user-mode
        // ChangeDisplaySettingsExW so no ghost monitor remains. On upstream
        // VDD 26.12.x, sending SETDISPLAYCOUNT 0 + RELOAD_DRIVER over the pipe
        // does not remove the display and crashes WUDFHost.exe (eventually
        // putting Root\MttVDD into CM_PROB_FAILED_POST_START), so only send
        // pipe disable commands if detachment failed or LegacyColon is active.
        let detached = match display_topo::detach_vdd_displays() {
            Ok(n) => {
                if n > 0 {
                    self.log_event(
                        LogLevel::Info,
                        format!("VDD 虚拟屏已从桌面分离（{context}，分离 {n} 个虚拟屏）"),
                    );
                }
                true
            }
            Err(err) => {
                self.log_event(
                    LogLevel::Warn,
                    format!("分离 VDD 虚拟屏失败（{context}）：{err}"),
                );
                false
            }
        };
        let pipe_ok = if !detached || vdd_bridge::effective_protocol() == VddProtocol::LegacyColon {
            match vdd_bridge::disable_display() {
                Ok(()) => true,
                Err(error) => {
                    self.log_event(
                        LogLevel::Warn,
                        format!(
                            "发送 VDD 管道关闭命令失败（{context}）：{error:#}。{}",
                            if detached {
                                "已通过 Windows 显示设置分离虚拟屏，桌面无幽灵副屏残留。"
                            } else {
                                "虚拟屏可能仍然存在；可在 Windows 显示设置中关闭。"
                            }
                        ),
                    );
                    false
                }
            }
        } else {
            false
        };
        if detached || pipe_ok {
            self.vdd_owned = false;
            self.vdd_config = None;
            if clear_runtime {
                let latest = display_topo::enumerate_displays();
                let still_present = latest.iter().any(|d| d.is_vdd);
                self.update_snapshot(|snapshot| {
                    snapshot.displays = latest;
                    snapshot.vdd.display_present = still_present;
                    snapshot.virtual_display.active = false;
                    snapshot.virtual_display.virtual_monitor = None;
                });
            }
            self.log_event(LogLevel::Info, format!("VDD 虚拟屏已关闭（{context}）"));
            true
        } else {
            self.update_snapshot(|snapshot| {
                snapshot.vdd.detail =
                    "关闭 VDD 虚拟屏失败；虚拟屏可能仍存在于 Windows 显示设置中。".to_string();
            });
            false
        }
    }

    fn cleanup_vdd_on_exit(&mut self) {
        if self.vdd_owned {
            let disable = self.settings().virtual_display.disable_on_exit;
            if disable {
                self.disable_vdd_best_effort("应用退出", true);
            } else {
                self.log_event(
                    LogLevel::Info,
                    "VDD 虚拟屏按“关闭输出时禁用虚拟屏=关”的设置保留；可在 Windows 显示设置中手动关闭",
                );
            }
        }
        self.shared
            .overlay_hwnd
            .store(0, std::sync::atomic::Ordering::Release);
    }
}

fn lock_settings(shared: &SharedControl) -> std::sync::MutexGuard<'_, AppSettings> {
    shared
        .settings
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Poll for the VDD monitor created by this request. A candidate must be new
/// relative to the pre-enable topology, not be the target itself, and appear
/// as a VDD/virtual display. Returns the latest topology even on timeout.
fn wait_for_vdd_display(
    before: &HashSet<MonitorKey>,
    target_key: &MonitorKey,
    expected_size: (u32, u32),
    timeout: Duration,
) -> (Option<DisplayInfo>, Vec<DisplayInfo>) {
    let deadline = Instant::now() + timeout;
    let mut latest: Vec<DisplayInfo>;
    let mut fallback: Option<DisplayInfo>;
    loop {
        latest = display_topo::enumerate_displays();
        fallback = None;
        let mut preexisting_match: Option<DisplayInfo> = None;
        for display in &latest {
            if display.key == *target_key || before.contains(&display.key) {
                // A previous VDD shutdown can leave the virtual monitor in
                // the topology (upstream driver reload limitation). If its
                // key survives a new apply, accept the pre-existing monitor
                // with the requested size instead of waiting for a "new"
                // key that will never appear. WGC startup itself is retried
                // below because DWM may still reject it briefly.
                if display.key != *target_key
                    && (display.is_vdd || display.device_kind == DeviceKind::Virtual)
                    && (display.width, display.height) == expected_size
                    && preexisting_match.is_none()
                {
                    preexisting_match = Some(display.clone());
                }
                continue;
            }
            if display.is_vdd || display.device_kind == DeviceKind::Virtual {
                if (display.width, display.height) == expected_size {
                    return (Some(display.clone()), latest);
                }
                if fallback.is_none() {
                    fallback = Some(display.clone());
                }
            }
        }
        if let Some(display) = preexisting_match {
            return (Some(display), latest);
        }
        if Instant::now() >= deadline {
            return (fallback, latest);
        }
        thread::sleep(Duration::from_millis(160));
    }
}

fn needs_extension(
    connected: &[DisplayInfo],
    source: Option<&DisplayInfo>,
    target: &DisplayInfo,
) -> bool {
    let physical = |d: &&DisplayInfo| {
        !d.is_vdd && matches!(d.device_kind, DeviceKind::Internal | DeviceKind::External)
    };
    !target.has_desktop()
        || source.is_some_and(|d| !d.has_desktop())
        || (connected.iter().filter(physical).count() >= 2
            && connected
                .iter()
                .filter(physical)
                .filter(|d| d.has_desktop())
                .count()
                < 2)
}

fn start_request_source_label(mode: OutputMode, source: &crate::model::SourceChoice) -> String {
    match mode {
        OutputMode::MirrorPrimary => "屏幕镜像（默认优先内置屏）".to_string(),
        OutputMode::Window => source.label(),
        OutputMode::VirtualStandard => "VDD 16:9 虚拟屏".to_string(),
        OutputMode::VirtualWide => "VDD 宽幅虚拟屏".to_string(),
    }
}

/// Find an already-active VDD virtual display in `displays` that satisfies the
/// requested resolution, refresh rate (within ±1.5 Hz for NTSC fractional rates
/// such as 59.94 vs 60), and bound render GPU.
fn find_matching_vdd_display(
    displays: &[DisplayInfo],
    target_key: &MonitorKey,
    want_w: u32,
    want_h: u32,
    want_refresh_hz: u32,
    want_gpu_name: &str,
) -> Option<DisplayInfo> {
    let want_gpu = want_gpu_name.trim();
    displays
        .iter()
        .find(|display| {
            if !display.is_vdd || display.key == *target_key {
                return false;
            }
            if display.width != want_w || display.height != want_h {
                return false;
            }
            let refresh_ok = display.refresh_hz <= 0.0
                || (display.refresh_hz - want_refresh_hz as f64).abs() <= 1.5;
            if !refresh_ok {
                return false;
            }
            want_gpu.is_empty()
                || want_gpu.eq_ignore_ascii_case("default")
                || display.adapter_name.trim().eq_ignore_ascii_case(want_gpu)
        })
        .cloned()
}

/// Determine whether the capture source and physical output target share the
/// same render GPU.
///
/// Physical monitors on the same GPU share `adapter_luid`. On Windows IddCx
/// (including Virtual Display Driver), the virtual display exposes its own
/// indirect adapter LUID in DXGI/DisplayConfig that differs from the physical
/// GPU's LUID even when VDD is attached to that exact GPU; DXGI reports the
/// bound render GPU's exact description in `DisplayInfo::adapter_name`.
fn check_gpu_affinity(
    source_luid: Option<u64>,
    source_adapter_name: Option<&str>,
    source_is_virtual: bool,
    target: &DisplayInfo,
) -> (bool, Option<String>) {
    let Some(luid) = source_luid else {
        return (true, None);
    };
    if luid == target.key.adapter_luid {
        return (true, None);
    }
    if source_is_virtual {
        let src_name = source_adapter_name.map(str::trim).unwrap_or("");
        let dst_name = target.adapter_name.trim();
        if !src_name.is_empty() && !dst_name.is_empty() && src_name.eq_ignore_ascii_case(dst_name) {
            return (true, None);
        }
        return (
            false,
            Some(format!(
                "跨显卡路径警告：虚拟屏渲染显卡「{}」（LUID {}）与目标显示器显卡「{}」（LUID {}）不一致；WGC 可能进行跨显卡拷贝，无法保证单卡零拷贝与最低延迟。",
                if src_name.is_empty() {
                    "未知"
                } else {
                    src_name
                },
                crate::model::format_luid(luid),
                if dst_name.is_empty() {
                    "未知"
                } else {
                    dst_name
                },
                target.key.luid_text(),
            )),
        );
    }
    (
        false,
        Some(format!(
            "跨显卡路径警告：捕获源所在显卡 LUID {} 与目标显示器 LUID {} 不同；WGC 可能进行跨显卡拷贝，无法保证单卡零拷贝与最低延迟。",
            crate::model::format_luid(luid),
            target.key.luid_text()
        )),
    )
}

// Keep some common imports exercised while feature gates evolve.
#[allow(dead_code)]
fn _engine_type_anchors() {
    let _ = (
        CaptureWindowInfo::default(),
        Calibration::default(),
        Rotation::Deg0,
        GeometryError::ZeroOutput,
        VirtualDisplayRuntime::default(),
        LogEntry {
            seq: 0,
            elapsed_ms: 0,
            level: LogLevel::Info,
            message: String::new(),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SourceChoice;

    fn display(
        gdi: &str,
        luid: u64,
        adapter_name: &str,
        width: u32,
        height: u32,
        refresh_hz: f64,
        is_vdd: bool,
    ) -> DisplayInfo {
        DisplayInfo {
            key: MonitorKey {
                gdi_device: gdi.to_string(),
                adapter_luid: luid,
                target_id: 1,
            },
            friendly_name: if is_vdd { "VDD by MTT" } else { "Monitor" }.to_string(),
            adapter_name: adapter_name.to_string(),
            x: 0,
            y: 0,
            width,
            height,
            refresh_hz,
            rotation_deg: 0,
            is_primary: false,
            device_kind: if is_vdd {
                DeviceKind::Virtual
            } else {
                DeviceKind::External
            },
            is_vdd,
            output_technology: "HDMI".to_string(),
            hdr_supported: false,
            hdr_enabled: false,
            bits_per_color: 8,
            sdr_white_nits: 80.0,
        }
    }

    #[test]
    fn mode_switch_pins_only_the_running_target_without_changing_the_auto_preference() {
        let shared = SharedControl::default();
        let (_tx, rx) = std::sync::mpsc::channel();
        let engine = Engine::new(shared, rx);
        let key = display("HDMI", 2, "GPU", 3840, 2160, 60., false).key;
        engine.update_snapshot(|s| {
            s.phase = EnginePhase::Stopping;
            s.active_target = Some(key.clone());
        });
        assert_eq!(engine.start_settings().target, Some(key));
        assert!(engine.settings().target.is_none());
        engine.update_snapshot(|s| s.phase = EnginePhase::Idle);
        assert!(engine.start_settings().target.is_none());
    }

    #[test]
    fn extension_is_requested_for_laptop_only_and_external_only_even_with_vdd() {
        let mut laptop = display("internal", 1, "GPU", 3200, 2000, 165., false);
        laptop.device_kind = DeviceKind::Internal;
        let mut external = display("hdmi", 2, "GPU", 3840, 2160, 120., false);
        let vdd = display("vdd", 3, "GPU", 1920, 1080, 60., true);
        let connected = [laptop.clone(), external.clone(), vdd.clone()];
        assert!(!needs_extension(&connected, Some(&laptop), &external));
        assert!(!needs_extension(
            &[laptop.clone(), vdd.clone()],
            None,
            &laptop
        ));
        laptop.width = 0;
        assert!(needs_extension(
            &[laptop.clone(), external.clone(), vdd.clone()],
            None,
            &external
        ));
        laptop.width = 3200;
        external.width = 0;
        assert!(needs_extension(
            &[laptop.clone(), external.clone(), vdd],
            Some(&laptop),
            &external
        ));
    }

    #[test]
    fn gpu_affinity_treats_iddcx_same_adapter_name_as_single_gpu() {
        let target = display(
            r"\\.\DISPLAY2",
            0x0001_4A61,
            "NVIDIA GeForce RTX 5060 Laptop GPU",
            3200,
            2000,
            165.0,
            false,
        );
        // IddCx exposes a distinct indirect LUID while reporting the bound
        // physical render GPU description.
        let (same, note) = check_gpu_affinity(
            Some(0x1444_8259),
            Some("NVIDIA GeForce RTX 5060 Laptop GPU"),
            true,
            &target,
        );
        assert!(same);
        assert!(note.is_none());

        // Different render GPU name on VDD must still warn.
        let (same_other, note_other) =
            check_gpu_affinity(Some(0x1444_8259), Some("Intel(R) Graphics"), true, &target);
        assert!(!same_other);
        assert!(
            note_other
                .as_deref()
                .is_some_and(|text| text.contains("Intel(R) Graphics") && text.contains("RTX 5060"))
        );

        // Physical source with different LUID still warns.
        let (same_phys, note_phys) = check_gpu_affinity(Some(0x0009_9999), None, false, &target);
        assert!(!same_phys);
        assert!(note_phys.is_some());
    }

    #[test]
    fn matching_vdd_display_reuses_exact_mode_and_gpu_only() {
        let target = display(
            r"\\.\DISPLAY2",
            0x0001_4A61,
            "NVIDIA GeForce RTX 5060 Laptop GPU",
            3200,
            2000,
            165.0,
            false,
        );
        let vdd = display(
            r"\\.\DISPLAY35",
            0x1444_8259,
            "NVIDIA GeForce RTX 5060 Laptop GPU",
            1920,
            1080,
            59.94,
            true,
        );
        let parsec = DisplayInfo {
            is_vdd: false,
            device_kind: DeviceKind::Virtual,
            ..display(
                r"\\.\DISPLAY36",
                0x1444_8260,
                "NVIDIA GeForce RTX 5060 Laptop GPU",
                1920,
                1080,
                60.0,
                false,
            )
        };
        let list = vec![target.clone(), parsec, vdd.clone()];

        // Exact resolution + fractional 59.94 vs 60 Hz + matching GPU -> reused.
        let found = find_matching_vdd_display(
            &list,
            &target.key,
            1920,
            1080,
            60,
            "NVIDIA GeForce RTX 5060 Laptop GPU",
        );
        assert_eq!(
            found.as_ref().map(|d| d.key.gdi_device.as_str()),
            Some(r"\\.\DISPLAY35")
        );

        // Different resolution (Mode B) -> not reused.
        assert!(
            find_matching_vdd_display(
                &list,
                &target.key,
                2560,
                1080,
                60,
                "NVIDIA GeForce RTX 5060 Laptop GPU",
            )
            .is_none()
        );

        // Different refresh rate -> not reused.
        assert!(
            find_matching_vdd_display(
                &list,
                &target.key,
                1920,
                1080,
                120,
                "NVIDIA GeForce RTX 5060 Laptop GPU",
            )
            .is_none()
        );

        // Different GPU -> not reused.
        assert!(
            find_matching_vdd_display(&list, &target.key, 1920, 1080, 60, "Intel(R) Graphics")
                .is_none()
        );

        // Non-VDD virtual display (Parsec) alone is never reused.
        assert!(
            find_matching_vdd_display(
                &list[..2],
                &target.key,
                1920,
                1080,
                60,
                "NVIDIA GeForce RTX 5060 Laptop GPU",
            )
            .is_none()
        );
    }

    #[test]
    fn start_request_source_label_reflects_active_mode() {
        let stale_window = SourceChoice::Window {
            hwnd: 42,
            title: "NVIDIA GeForce Overlay DT".to_string(),
        };
        assert_eq!(
            start_request_source_label(OutputMode::VirtualStandard, &stale_window),
            "VDD 16:9 虚拟屏"
        );
        assert_eq!(
            start_request_source_label(OutputMode::VirtualWide, &stale_window),
            "VDD 宽幅虚拟屏"
        );
        assert_eq!(
            start_request_source_label(OutputMode::MirrorPrimary, &stale_window),
            "屏幕镜像（默认优先内置屏）"
        );
        assert!(
            start_request_source_label(OutputMode::Window, &stale_window)
                .contains("NVIDIA GeForce Overlay DT")
        );
    }
}
